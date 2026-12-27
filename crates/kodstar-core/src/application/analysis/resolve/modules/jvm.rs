// Purpose: Java·Kotlin wildcard의 모듈 존재와 파일 소유 선언을 범위별로 조회한다.
// Pattern: Indexed Lookup.
// Usage: prepare_jvm이 해석 연결마다 준비하고 scope_imports가 선언 순서대로 소비한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/namespaces.rs, crates/kodstar-core/src/application/analysis/resolve/scope_imports.rs.

use crate::application::analysis::resolve::{FileContext, Lookup};
use crate::domain::{diagnostics::Result, languages::Language};
use crate::infrastructure::index::cached::Sql;
use rusqlite::params;

pub(in super::super) fn prepare_stars(c: &Sql<'_>) -> Result<()> {
    c.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS resolution_jvm_stars(
            file INTEGER,scope INTEGER,binding INTEGER,raw INTEGER,prefix INTEGER,
            local INTEGER,external INTEGER,PRIMARY KEY(file,scope,binding)) WITHOUT ROWID;
         DELETE FROM resolution_jvm_stars;",
    )?;
    let mut imports = c.cached_prepare(
        "SELECT b.file_id,b.scope_id,b.id,b.module_name,b.imported_name,f.language,f.package,
                m.value,i.value
         FROM bindings_rows b CROSS JOIN files_rows f ON f.id=b.file_id
         JOIN atoms m ON m.id=b.module_name LEFT JOIN atoms i ON i.id=b.imported_name
         WHERE b.name=(SELECT id FROM atoms WHERE value='*')
           AND b.kind IN (SELECT id FROM atoms WHERE value IN ('import','export','include'))
           AND f.language IN (SELECT id FROM atoms WHERE value IN ('java','kotlin'))",
    )?;
    let mut rows = imports.query([])?;
    while let Some(row) = rows.next()? {
        let language: i64 = row.get(5)?;
        let package: i64 = row.get(6)?;
        let raw: String = row.get(7)?;
        let prefix: Option<String> = row.get(8)?;
        let simple = prefix.as_deref().is_none_or(|p| p == "*")
            && raw.split('.').take(32).count() < 32
            && raw.split('.').all(|part| {
                !matches!(part, "" | "crate" | "self" | "super")
                    && part.chars().all(|ch| ch.is_alphanumeric() || ch == '_')
            });
        let mut local = false;
        let mut external = false;
        if simple {
            let mut module = raw.as_str();
            loop {
                let known: bool = c.cached_row(
                    "SELECT EXISTS(SELECT 1 FROM files_rows WHERE language=?1 AND package=?2
                       AND module=(SELECT id FROM atoms WHERE value=?3)
                       AND status=(SELECT id FROM atoms WHERE value='analyzed'))",
                    params![language, package, module],
                    |r| r.get(0),
                )?;
                if known {
                    local = module == raw;
                    break;
                }
                let Some((parent, _)) = module.rsplit_once('.') else {
                    external = true;
                    break;
                };
                module = parent;
            }
        }
        c.cached_execute(
            "INSERT INTO resolution_jvm_stars VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, Option<i64>>(4)?,
                local,
                external
            ],
        )?;
    }
    Ok(())
}

impl Lookup<'_, '_> {
    pub(in super::super) fn jvm_lookup(&self, context: &FileContext) -> bool {
        self.fact.is_some()
            && matches!(self.language, Language::Kotlin | Language::Java)
            && self.language == context.language
            && context.input_format == Some(self.language)
    }

    pub(in super::super) fn jvm_stars(
        &mut self,
        context: &FileContext,
        scope: u32,
        name: &str,
        depth: usize,
    ) -> Result<bool> {
        if depth >= 31 || name == "*" || name.contains("::") || self.prepared.module_exports {
            return Ok(false);
        }
        let mut imports = self.connection.cached_prepare(
            "SELECT b.binding,m.value,i.value,b.local,b.external,j.id
             FROM resolution_jvm_stars b CROSS JOIN atoms m ON m.id=b.raw
             LEFT JOIN atoms i ON i.id=b.prefix
             LEFT JOIN resolution_jvm j ON b.local AND j.language=(SELECT id FROM atoms WHERE value=?3)
               AND j.package=?4 AND j.module=b.raw AND j.name=(SELECT id FROM atoms WHERE value=?5)
               AND j.importable
             WHERE b.file=?1 AND b.scope=?2 ORDER BY b.binding",
        )?;
        let mut rows = imports.query(params![
            context.id,
            scope,
            context.language.as_str(),
            context.package_id,
            context.language.lookup_key(name)
        ])?;
        let mut previous = None;
        while let Some(row) = rows.next()? {
            let binding: i64 = row.get(0)?;
            let candidate: Option<i64> = row.get(5)?;
            if let Some(id) = candidate {
                self.connection.cached_execute(
                    "INSERT OR IGNORE INTO resolution_candidates VALUES(?1)",
                    [id],
                )?;
            }
            if previous == Some(binding) {
                continue;
            }
            previous = Some(binding);
            let module: String = row.get(1)?;
            if row.get::<_, bool>(3)? {
                self.dependency("module", &format!("{}:{module}", context.package), true)?;
                if candidate.is_none() {
                    self.rule = "explicit_module_export";
                }
            } else if row.get::<_, bool>(4)? && depth + module.split('.').count() < 32 {
                // A missing dotted package probes each parent before emitting
                // one external target. Preserve all negative lookup evidence.
                let mut path = module.as_str();
                loop {
                    self.dependency("module", &format!("{}:{path}", context.package), false)?;
                    let Some((parent, _)) = path.rsplit_once('.') else {
                        break;
                    };
                    path = parent;
                }
                self.external_target(&format!(
                    "{}:module:{}::{name}",
                    context.language.as_str(),
                    module.replace('.', "::")
                ))?;
                self.reason = Some("external module API is not indexed");
                self.rule = "explicit_external_import";
            } else {
                let prefix: Option<String> = row.get(2)?;
                self.star_target(context, scope, &module, prefix.as_deref(), name, depth)?;
            }
        }
        Ok(previous.is_some())
    }
}
