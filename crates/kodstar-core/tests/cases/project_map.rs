// Purpose: 프로젝션 범위, 미사용 부분 그래프와 증분 전환을 공개 조회로 확인한다.
// Pattern: Integration Test.
// Usage: engine 통합 검사에서 임시 프로젝트를 인덱싱한다.
// Related: crates/kodstar-core/src/application/query/overview.rs, crates/kodstar-core/src/application/query/unused.rs.

use crate::support::*;
use kodstar_core::*;

fn candidates(project: &Project) -> Result<Vec<String>> {
    let rows = project.query(Query::Unused)?;
    let mut names = Vec::new();
    for row in rows.rows {
        let QueryRow::Overview(item) = row else {
            panic!("expected a candidate")
        };
        let OverviewRow::UnusedCandidate { symbol, .. } = *item else {
            panic!("expected a candidate")
        };
        names.push(symbol.name);
    }
    names.sort_unstable();
    Ok(names)
}

#[test]
fn a_small_map_includes_boundaries_and_hubs_even_with_many_directories() -> TestResult {
    let p = Project::new()?;
    for i in 0..20 {
        p.write(&format!("part{i}/empty.ts"), "export const n=1;")?;
    }
    p.write("lib/base.ts", "export function base(){}")?;
    p.write(
        "client/use.ts",
        "import {base} from '../lib/base'; export function run(){base()}",
    )?;
    p.build(false)?;
    let rows = p.run(Command::Query(Box::new(QueryRequest {
        query: Query::Overview,
        options: QueryOptions {
            limit: Limit::Count(5.try_into()?),
            ..Default::default()
        },
    })))?;
    assert!(rows.summary.unwrap().truncated);
    let kinds = rows
        .rows
        .iter()
        .map(|r| serde_json::to_value(r).unwrap()["kind"].clone())
        .collect::<Vec<_>>();
    for expected in ["module", "module_dependency", "hub"] {
        assert!(kinds.iter().any(|k| k == expected), "{kinds:?}");
    }
    Ok(())
}

#[test]
fn unused_candidates_include_isolated_cycles_and_follow_new_roots() -> TestResult {
    let p = Project::new()?;
    let file = "src/main.rs";
    let source = r#"pub fn entry(){kept();}
fn kept(){}
fn main(){entry();}
fn left(){right();}
fn right(){left();}
fn orphan(){}
#[test]
fn registered(){}
"#;
    p.write(file, source)?;
    p.build(false)?;
    assert_eq!(candidates(&p)?, ["left", "orphan", "right"]);
    p.write(file, &source.replace("entry();", "entry();left();"))?;
    p.build(false)?;
    assert_eq!(candidates(&p)?, ["orphan"]);
    Ok(())
}

#[test]
fn unused_protects_exports_callbacks_and_registration_across_languages() -> TestResult {
    let p = Project::new()?;
    p.write(
        "app.ts",
        r#"function hook() {}
function renamed() {}
export {renamed as emit};
export function start() { setTimeout(hook, 1); }
function staleTs() {}"#,
    )?;
    p.write(
        "app.py",
        r#"__all__ = ['_api']
def _api(): pass
@register
def _plugin(): pass
def _handler(): pass
def main(): register(_handler)
def _stale_py(): pass
"#,
    )?;
    p.write(
        "app.c",
        r#"void listen(void (*callback)(void));
static void handler(void) {}
static void stale_c(void) {}
void start(void) { listen(handler); }
"#,
    )?;
    p.write(
        "lib.rs",
        r#"fn cb() {}
pub fn run() { register(cb); }
fn stale_rs() {}
"#,
    )?;
    p.build(false)?;
    let names = candidates(&p)?;
    assert_eq!(names, ["_stale_py", "staleTs", "stale_c", "stale_rs"]);
    let limited = p.run(Command::Query(Box::new(QueryRequest {
        query: Query::Unused,
        options: QueryOptions {
            max_nodes: Limit::Count(1.try_into()?),
            ..Default::default()
        },
    })))?;
    let summary = limited.summary.unwrap();
    assert!(
        !summary.complete && summary.truncated && summary.reasons.contains(&"unused_scan_limit")
    );
    Ok(())
}

#[test]
fn only_explicitly_private_unregistered_methods_are_suggested() -> TestResult {
    let p = Project::new()?;
    p.write(
        "Access.cs",
        r#"class Access {
    private void staleCs() {}
    [Register] private void Callback() {}
    private void Used() {}
    public void Run() { Used(); }
}"#,
    )?;
    p.write(
        "App.java",
        r#"class App {
    private void staleJava() {}
    @Test private void annotated() {}
    private void retained() {}
    public Runnable job() { return this::retained; }
}"#,
    )?;
    p.write("App.kt", "private fun staleKt() {}\nfun openApi() {}\n")?;
    p.write(
        "Service.php",
        "<?php class Service { private function stalePhp() {} public function api() {} }",
    )?;
    p.write(
        "Service.scala",
        "class Service { private def staleScala(): Unit = {} }\n",
    )?;
    p.build(false)?;
    for (name, prefix) in [("App::staleJava", false), ("App::stale", true)] {
        let found = p.query(Query::Search {
            name: name.into(),
            prefix,
        })?;
        assert!(
            matches!(found.rows.as_slice(),[QueryRow::Symbol(hit)] if hit.qualified_name=="App::staleJava")
        );
    }
    let names = candidates(&p)?;
    assert_eq!(
        names,
        ["staleCs", "staleJava", "staleKt", "stalePhp", "staleScala"]
    );
    Ok(())
}

#[test]
fn unused_respects_package_exports_and_ordered_ruby_visibility() -> TestResult {
    let p = Project::new()?;
    p.write(
        "lib.lisp",
        r#"(defpackage :shop (:use :cl) (:export :entry))
(in-package :shop)
(defun entry () (internal))
(defun internal () 1)
(defun orphan () 2)
"#,
    )?;
    p.write(
        "app.rb",
        r#"class Checkout
  def run
    retained()
  end
  private
  def retained
    1
  end
  def stale
    2
  end
  public
  def api
    3
  end
end
"#,
    )?;
    p.build(false)?;
    let names = candidates(&p)?;
    assert_eq!(names, ["orphan", "stale"]);
    Ok(())
}
