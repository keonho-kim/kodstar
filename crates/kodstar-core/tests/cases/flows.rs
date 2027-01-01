// Purpose: Check source-to-query data flow, control dependence and recursive retraction.
// Pattern: Integration test.
// Usage: cargo test -p kodstar-core --test engine flows.
// Related: crates/kodstar-core/tests/support/mod.rs, crates/kodstar-core/src/application/query/flow.rs.

use crate::support::*;
use kodstar_core::*;

fn returns(
    p: &Project,
    file: &str,
    name: &str,
) -> std::result::Result<Vec<String>, Box<dyn std::error::Error>> {
    let result = p.query(Query::Flow {
        selector: selector(file, name),
    })?;
    let Some(QueryRow::Flow {
        kind: "return",
        inputs,
        ..
    }) = result.rows.first()
    else {
        return Err(format!("{name} missing return flow {:?}", result.summary).into());
    };
    Ok(inputs.clone())
}

#[test]
fn call_sites_fields_and_postdominators_keep_unrelated_inputs_out() -> TestResult {
    let p = Project::new()?;
    p.write("f.py","def choose(first, second):\n    return second\n\ndef outer(a, b, flag):\n    r = choose(a, b)\n    unused = choose(b, a)\n    box.left = r\n    box.right = unused\n    if flag:\n        box.left = b\n    return box.left\n")?;
    p.build(false)?;
    assert_eq!(returns(&p, "f.py", "outer")?, ["b"]);
    let result = p.query(Query::Flow {
        selector: selector("f.py", "outer"),
    })?;
    assert!(
        result
            .rows
            .iter()
            .any(|r| matches!(r,QueryRow::Flow{kind:"control",line:9,target,..} if target=="10")),
        "{:?}",
        result.rows
    );
    assert!(
        !result
            .rows
            .iter()
            .any(|r| matches!(r,QueryRow::Flow{kind:"control",target,..} if target=="11"))
    );
    Ok(())
}

#[test]
fn updates_cross_recursive_calls_and_remove_the_last_support() -> TestResult {
    let p = Project::new()?;
    p.write("a.py","def a(x):\n    if x:\n        return x\n    return b(x)\n\ndef b(y):\n    return a(y)\n\ndef client(z):\n    return b(z)\n")?;
    p.build(false)?;
    assert_eq!(returns(&p, "a.py", "client")?, ["z"]);
    p.write("a.py","def a(x):\n    if x:\n        return 0\n    return b(x)\n\ndef b(y):\n    return a(y)\n\ndef client(z):\n    return b(z)\n")?;
    p.build(false)?;
    assert!(returns(&p, "a.py", "client")?.is_empty());
    p.build(true)?;
    assert!(returns(&p, "a.py", "client")?.is_empty());
    Ok(())
}

#[test]
fn dereference_updates_the_pointee_and_unreachable_stores_are_ignored() -> TestResult {
    let p = Project::new()?;
    p.write(
        "a.c",
        "int f(int x, int y) { int z = x; int *p = &z; *p = y; return z; z = x; }\n",
    )?;
    p.build(false)?;
    assert_eq!(returns(&p, "a.c", "f")?, ["y"]);
    Ok(())
}

#[test]
fn schema_and_framework_links_use_exact_keys_and_refresh_on_provider_edits() -> TestResult {
    let p = Project::new()?;
    p.write(
        "schema.sql",
        "DROP TABLE orders IF EXISTS; CREATE MEMORY TABLE orders (id INT);",
    )?;
    p.write("api.proto","syntax = \"proto3\"; package app; message Request {} service Store { rpc Read(Request) returns (Request); }")?;
    p.write(
        "types.graphql",
        "schema { \"Root operation\" query: CatalogRoot }\ntype CatalogRoot { items: String }\nquery List { items }",
    )?;
    p.write(
        "openapi.yaml",
        "openapi: 3.0.0\npaths:\n  /items:\n    get:\n      operationId: listItems\n",
    )?;
    p.write("server.ts","@Controller('items') export class Catalog { @Get() list() { return 1; } }\n@Injectable() export class Storage {}\n")?;
    p.write("client.ts","export function read() { const prefix='/'; const url=prefix+'items'; fetch(url); db.query('SELECT id FROM orders'); inject('Storage'); client.rpc('app.Store.Read'); }\n")?;
    p.build(false)?;
    for (file, source, expected) in [
        (
            "client.ts",
            "read",
            vec!["Storage", "listItems", "orders", "Read"],
        ),
        ("openapi.yaml", "listItems", vec!["list"]),
        ("types.graphql", "List", vec!["items"]),
        ("api.proto", "Read", vec!["Request"]),
    ] {
        let deps = p.query(Query::Deps {
            selector: selector(file, source),
        })?;
        let names: Vec<_> = relationships(&deps)
            .iter()
            .filter(|e| e.relation == "depends_on")
            .filter_map(|e| e.target.as_ref().map(|t| t.name.clone()))
            .collect();
        for target in expected {
            assert!(
                names.iter().any(|s| s == target),
                "{file} {target} not among {names:?}"
            );
        }
    }
    p.write("server.ts", "@Injectable() export class Other {}\n")?;
    p.build(false)?;
    let deps = p.query(Query::Deps {
        selector: selector("client.ts", "read"),
    })?;
    assert!(
        !relationships(&deps)
            .iter()
            .any(|r| r.target.as_ref().is_some_and(|s| s.name == "Storage"))
    );
    Ok(())
}

#[test]
fn active_capture_serves_scoped_queries_without_publishing_a_partial_index() -> TestResult {
    let p = Project::new()?;
    p.write("lib0.py", "def source(x):\n    return x\n")?;
    for i in 1..=36 {
        let before = if i == 1 {
            String::from("source")
        } else {
            format!("item{}", i - 1)
        };
        p.write(
            &format!("lib{i}.py"),
            &format!("from lib{} import {before} as item{i}\n", i - 1),
        )?;
    }
    p.write(
        "main.py",
        "from lib36 import item36 as take\ndef entry(x):\n    return take(x)\n",
    )?;
    p.write("other.py", "def absent():\n    return 0\n")?;
    let mut preview = Collected::default();
    let mut asked = false;
    let report = p.engine.init(
        &p.options(),
        InitOptions::default(),
        &Cancellation::default(),
        &mut |stage| {
            if stage.phase == "parse" && !asked {
                asked = true;
                let summary = p.engine.query(
                    &p.options(),
                    &Query::Flow {
                        selector: selector("main.py", "entry"),
                    },
                    &QueryOptions::default(),
                    &Cancellation::default(),
                    &mut preview,
                )?;
                assert!(!summary.complete && summary.reasons.contains(&"index_building"));
            }
            Ok(())
        },
    )?;
    assert_eq!(report.coverage.analyzed_files, 39);
    let meta = preview.metadata.ok_or("missing early response")?;
    assert_eq!(meta.generation, None);
    assert_eq!(meta.coverage.analyzed_files, 38);
    assert!(matches!(&preview.rows[0],QueryRow::Flow{inputs,..} if inputs==&["x"]));
    assert_eq!(returns(&p, "main.py", "entry")?, ["x"]);
    Ok(())
}

#[test]
fn long_reexport_path_terminates_at_the_renamed_definition() -> TestResult {
    let p = Project::new()?;
    p.write("lib.ts", "export function seed(x: number) { return x; }")?;
    let mut prev = "lib".to_string();
    let mut name = "seed".to_string();
    for i in 0..48 {
        p.write(
            &format!("hop{i}.ts"),
            &format!("export {{ {name} as f{i} }} from './{prev}';"),
        )?;
        name = format!("f{i}");
        prev = format!("hop{i}");
    }
    p.write(
        "main.ts",
        "import {f47} from './hop47'; export function main(x: number){return f47(x);}",
    )?;
    p.build(false)?;
    let links = p.query(Query::Deps {
        selector: selector("main.ts", "main"),
    })?;
    assert!(
        relationships(&links)
            .iter()
            .any(|r| r.relation == "calls" && r.target.as_ref().is_some_and(|s| s.name == "seed")),
        "{:?}",
        links.rows
    );
    Ok(())
}

#[test]
fn field_selection_matches_the_invocation_and_retracts_on_change() -> TestResult {
    let p = Project::new()?;
    p.write("box.py","def pick(box):\n    return box.left\n\ndef get(a,b):\n    box = Box()\n    other = box\n    other.left = a\n    box.right = b\n    return pick(box)\n")?;
    p.build(false)?;
    assert_eq!(returns(&p, "box.py", "get")?, ["a"]);
    p.write("box.py","def pick(box):\n    return box.right\n\ndef get(a,b):\n    box = Box()\n    other = box\n    other.left = a\n    box.right = b\n    return pick(box)\n")?;
    p.build(false)?;
    assert_eq!(returns(&p, "box.py", "get")?, ["b"]);
    Ok(())
}

#[test]
fn directed_witnesses_match_ordered_walks_after_component_split_and_merge() -> TestResult {
    let p = Project::new()?;
    let mut edges = vec![
        (0, 1),
        (1, 2),
        (2, 0),
        (1, 3),
        (2, 3),
        (3, 4),
        (4, 5),
        (5, 6),
        (6, 5),
        (7, 8),
        (9, 8),
        (8, 10),
    ];
    for change in [None, Some((6, 7)), Some((3, 4))] {
        if let Some(bridge) = change
            && !edges.contains(&bridge)
        {
            edges.push(bridge)
        } else if let Some(bridge) = change {
            edges.retain(|&e| e != bridge)
        }
        let mut source = String::new();
        for n in 0..11 {
            source += &format!("def n{n}():\n    pass\n");
            for &(_, to) in edges.iter().filter(|(a, _)| *a == n) {
                source += &format!("    n{to}()\n");
            }
        }
        p.write("route.py", &source)?;
        p.build(false)?;
        for (from, to) in [
            (0, 6),
            (6, 0),
            (0, 10),
            (9, 10),
            (10, 9),
            (2, 5),
            (7, 3),
            (8, 1),
            (10, 0),
        ] {
            for direction in [Direction::Out, Direction::In] {
                let query = Query::Path {
                    from: selector("route.py", &format!("n{from}")),
                    to: selector("route.py", &format!("n{to}")),
                };
                let read = |max_nodes| -> Result<Vec<(String, String)>> {
                    let mut output = Collected::default();
                    let opts = QueryOptions {
                        direction: Some(direction),
                        refresh: Refresh::None,
                        max_nodes,
                        ..QueryOptions::default()
                    };
                    p.engine.query(
                        &p.options(),
                        &query,
                        &opts,
                        &Cancellation::default(),
                        &mut output,
                    )?;
                    Ok(relationships(&output)
                        .iter()
                        .filter_map(|r| {
                            Some((r.source.name.clone(), r.target.as_ref()?.name.clone()))
                        })
                        .collect())
                };
                let path = read(Limit::Default)?;
                assert_eq!(
                    path,
                    read(Limit::Unlimited)?,
                    "{from}->{to} {direction:?} after {change:?}"
                );
                if (from, to, direction) == (0, 10, Direction::Out) {
                    assert_eq!(!path.is_empty(), change == Some((6, 7)))
                }
            }
        }
    }
    Ok(())
}

#[test]
fn allocation_evidence_selects_a_factory_receiver_only_on_agreeing_exits() -> TestResult {
    let p = Project::new()?;
    let source = "class Left { hit() {} }\nclass Right { hit() {} }\nfunction make(c: boolean) { if(c) { return new Left(); } return new Left(); }\nexport function run() { const target = make(true); target.hit(); }";
    p.write("factory.ts", source)?;
    p.build(false)?;
    let deps = || {
        p.query(Query::Deps {
            selector: selector("factory.ts", "run"),
        })
    };
    let unique = deps()?;
    assert!(
        relationships(&unique)
            .iter()
            .any(|e| e.resolution == "inferred"
                && e.target
                    .as_ref()
                    .is_some_and(|s| s.name == "hit" && s.qualified_name.contains("Left"))),
        "{:?}",
        unique.rows
    );
    p.write(
        "factory.ts",
        &source.replacen("new Left()", "new Right()", 1),
    )?;
    p.build(false)?;
    let split = deps()?;
    assert!(
        !relationships(&split)
            .iter()
            .any(|e| e.target.as_ref().is_some_and(|s| s.name == "hit"))
    );
    Ok(())
}

#[test]
fn query_scopes_do_not_resolve_a_cte_to_an_unrelated_physical_table() -> TestResult {
    let p = Project::new()?;
    p.write(
        "db.sql",
        "CREATE TABLE source_data (v INT); CREATE TABLE alias_data (v INT);",
    )?;
    p.write("load.py","def run():\n    db.execute('WITH alias_data AS (SELECT v FROM source_data) SELECT v FROM alias_data')\n")?;
    p.build(false)?;
    let links = p.query(Query::Deps {
        selector: selector("load.py", "run"),
    })?;
    let targets: Vec<_> = relationships(&links)
        .into_iter()
        .filter(|r| r.relation == "depends_on")
        .filter_map(|r| r.target.as_ref().map(|s| s.name.as_str()))
        .collect();
    assert_eq!(targets, ["source_data"]);
    Ok(())
}

#[test]
fn input_above_a_machine_word_survives_the_interprocedural_join() -> TestResult {
    let p = Project::new()?;
    let names = (0..384)
        .map(|i| format!("a{i}"))
        .collect::<Vec<_>>()
        .join(",");
    p.write(
        "many.py",
        &format!(
            "def last({names}):\n    return a383\n\ndef caller({names}):\n    return last({names})\n"
        ),
    )?;
    p.build(false)?;
    assert_eq!(returns(&p, "many.py", "caller")?, ["a383"]);
    Ok(())
}

#[test]
fn projected_fields_survive_multiple_call_frames_and_separate_sites() -> TestResult {
    let p = Project::new()?;
    p.write("chain.py","def read(v):\n    return v.left\n\ndef wrap(t):\n    return read(t)\n\ndef pick(a, b):\n    obj = Box()\n    obj.left = a\n    obj.right = b\n    return wrap(obj)\n")?;
    p.build(false)?;
    assert_eq!(returns(&p, "chain.py", "pick")?, ["a"]);
    Ok(())
}

#[test]
fn constant_branch_transformers_are_instantiated_at_each_call_site() -> TestResult {
    let p = Project::new()?;
    p.write("flags.py","def choose(flag, a, b):\n    if flag:\n        return a\n    return b\n\ndef forward(k,x,y):\n    return choose(k,x,y)\n\ndef on(i,j):\n    v = True\n    return forward(v,i,j)\n\ndef off(i,j):\n    return forward(False,i,j)\n")?;
    p.build(false)?;
    assert_eq!(returns(&p, "flags.py", "on")?, ["i"]);
    assert_eq!(returns(&p, "flags.py", "off")?, ["j"]);
    Ok(())
}

#[test]
fn a_store_crosses_the_matching_pointer_only() -> TestResult {
    let p = Project::new()?;
    p.write("store.c","void put(int *out, int value){ *out=value; }\nint read_value(int good, int other){ int x=0; int y=0; put(&x,good); put(&y,other); return x; }\n")?;
    p.build(false)?;
    assert_eq!(returns(&p, "store.c", "read_value")?, ["good"]);
    Ok(())
}

#[test]
fn guaranteed_store_kills_the_previous_input_but_a_conditional_store_keeps_it() -> TestResult {
    let p = Project::new()?;
    p.write("effect.c","void put(int *out, int value) { *out=value; }\nvoid maybe(int *out, int value, int enabled){ if(enabled) *out=value; }\nint replace(int old, int fresh){ int x=old; put(&x,fresh); return x; }\nint retain(int old, int fresh, int enabled){ int x=old; maybe(&x,fresh,enabled); return x; }\n")?;
    p.build(false)?;
    assert_eq!(returns(&p, "effect.c", "replace")?, ["fresh"]);
    assert_eq!(returns(&p, "effect.c", "retain")?, ["old", "fresh"]);
    Ok(())
}

#[test]
fn sibling_calls_do_not_accumulate_artificial_writes_to_values_passed_by_name() -> TestResult {
    let p = Project::new()?;
    let lines = "    ignore(x)\n".repeat(300);
    p.write(
        "fan.py",
        &format!("def ignore(x): return 0\n\ndef use(x):\n{lines}    return x\n"),
    )?;
    p.build(false)?;
    let result = p.query(Query::Flow {
        selector: selector("fan.py", "use"),
    })?;
    assert!(result.summary.is_some_and(|s| s.complete));
    assert!(matches!(result.rows.first(),Some(QueryRow::Flow{inputs,..}) if inputs==&["x"]));
    Ok(())
}

#[test]
fn recursive_projections_keep_the_base_path_and_report_infinite_growth() -> TestResult {
    let p = Project::new()?;
    p.write("list.py","def pick(node, unused):\n    if node:\n        return node.value\n    return pick(node.next, unused)\n")?;
    p.build(false)?;
    let result = p.query(Query::Flow {
        selector: selector("list.py", "pick"),
    })?;
    assert!(
        result
            .summary
            .ok_or("missing summary")?
            .reasons
            .contains(&"flow_partial")
    );
    assert!(
        returns(&p, "list.py", "pick")?
            .iter()
            .all(|v| v.starts_with("node"))
    );
    Ok(())
}
