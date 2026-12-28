// Purpose: Java·Kotlin wildcard의 모듈 존재와 파일 소유 선언을 범위별로 조회한다.
// Pattern: Indexed Lookup.
// Usage: prepare_jvm이 해석 연결마다 준비하고 scope_imports가 선언 순서대로 소비한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/namespaces.rs, crates/kodstar-core/src/application/analysis/resolve/scope_imports.rs.

use crate::application::analysis::resolve::{FileContext, Lookup};
use crate::domain::{diagnostics::Result, languages::Language};
use crate::infrastructure::index::cached::Sql;
use rusqlite::{OptionalExtension, params};

pub(in super::super) fn tables(c: &Sql<'_>) -> Result<()> {
    c.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS resolution_jvm_imports(
            language INTEGER,package INTEGER,raw INTEGER,local INTEGER,
            PRIMARY KEY(language,package,raw)) WITHOUT ROWID;
         CREATE TEMP TABLE IF NOT EXISTS resolution_jvm_stars(
            file INTEGER,scope INTEGER,binding INTEGER,raw INTEGER,prefix INTEGER,
            local INTEGER,PRIMARY KEY(file,scope,binding)) WITHOUT ROWID;
         DELETE FROM resolution_jvm_imports;
         DELETE FROM resolution_jvm_stars;",
    )?;
    Ok(())
}

pub(in super::super) fn prepare_stars(c: &Sql<'_>) -> Result<()> {
    tables(c)?;
    {
        // Locality depends on a package, not the importing file or symbol.
        // Only cache leaves with a definite module or no matching ancestor.
        let mut imports = c.cached_prepare(
            "SELECT DISTINCT f.language,f.package,b.module_name
             FROM bindings_rows b CROSS JOIN files_rows f ON f.id=b.file_id
             WHERE b.module_name IS NOT NULL
               AND b.kind IN (SELECT id FROM atoms WHERE value IN ('import','export','include'))
               AND f.language IN (SELECT id FROM atoms WHERE value IN ('java','kotlin'))",
        )?;
        let mut rows = imports.query([])?;
        while let Some(row) = rows.next()? {
            let language: i64 = row.get(0)?;
            let package: i64 = row.get(1)?;
            let id: i64 = row.get(2)?;
            let raw: String =
                c.cached_row("SELECT value FROM atoms WHERE id=?1", [id], |r| r.get(0))?;
            if raw.split('.').take(32).count() >= 32
                || !raw.split('.').all(|part| {
                    !matches!(part, "" | "crate" | "self" | "super")
                        && part.chars().all(|ch| ch.is_alphanumeric() || ch == '_')
                })
            {
                continue;
            }
            let mut module = raw.as_str();
            loop {
                let known: bool = c.cached_row(
                    "SELECT EXISTS(SELECT 1 FROM files_rows WHERE language=?1 AND package=?2
                       AND module=(SELECT id FROM atoms WHERE value=?3)
                       AND status=(SELECT id FROM atoms WHERE value='analyzed'))",
                    params![language, package, module],
                    |r| r.get(0),
                )?;
                if known || !module.contains('.') {
                    if !known || module == raw {
                        c.cached_execute(
                            "INSERT INTO resolution_jvm_imports VALUES(?1,?2,?3,?4)",
                            params![language, package, id, known],
                        )?;
                    }
                    break;
                }
                if let Some((parent, _)) = module.rsplit_once('.') {
                    module = parent;
                }
            }
        }
    }
    c.execute_batch(
        "INSERT INTO resolution_jvm_stars
         SELECT b.file_id,b.scope_id,b.id,b.module_name,b.imported_name,p.local
         FROM bindings_rows b CROSS JOIN files_rows f ON f.id=b.file_id
         LEFT JOIN resolution_jvm_imports p ON p.language=f.language AND p.package=f.package
           AND p.raw=b.module_name AND (b.imported_name IS NULL OR b.imported_name=b.name)
         WHERE b.name=(SELECT id FROM atoms WHERE value='*') AND b.module_name IS NOT NULL
           AND b.kind IN (SELECT id FROM atoms WHERE value IN ('import','export','include'))
           AND f.language IN (SELECT id FROM atoms WHERE value IN ('java','kotlin'));",
    )?;
    Ok(())
}

impl Lookup<'_, '_> {
    pub(in super::super) fn jvm_lookup(&self, context: &FileContext) -> bool {
        self.fact.is_some()
            && matches!(self.language, Language::Kotlin | Language::Java)
            && self.language == context.language
            && context.input_format == Some(self.language)
    }

    pub(super) fn jvm_import(&self, context: &FileContext, module: &str) -> Result<Option<bool>> {
        if let Some(catalog) = &self.prepared.catalog
            && let Some(known) = catalog.jvm_path(context, module)?
        {
            return Ok(known);
        }
        Ok(self
            .connection
            .cached_row(
                "SELECT local FROM resolution_jvm_imports
             WHERE language=(SELECT id FROM atoms WHERE value=?1)
               AND package=?2 AND raw=(SELECT id FROM atoms WHERE value=?3)",
                params![context.language.as_str(), context.package_id, module],
                |r| r.get(0),
            )
            .optional()?)
    }

    // The ordinary dotted lookup probes every parent and then publishes
    // one external target. Keep all the negative keys for invalidation.
    pub(in super::super) fn jvm_external(
        &mut self,
        context: &FileContext,
        module: &str,
        name: &str,
    ) -> Result<()> {
        let mut path = module;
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
        Ok(())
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
        if let Some(catalog) = &self.prepared.catalog
            && let Some(found) = catalog.jvm_stars(self, context, scope, name, depth)?
        {
            return Ok(found);
        }
        let mut imports = self.connection.cached_prepare(
            "SELECT b.binding,m.value,i.value,b.local,j.id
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
            let candidate: Option<i64> = row.get(4)?;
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
            let local = row.get::<_, Option<bool>>(3)?;
            if local == Some(true) {
                self.dependency("module", &format!("{}:{module}", context.package), true)?;
                if candidate.is_none() {
                    self.rule = "explicit_module_export";
                }
            } else if local == Some(false) && depth + module.split('.').count() < 32 {
                self.jvm_external(context, &module, name)?;
            } else {
                let prefix: Option<String> = row.get(2)?;
                self.star_target(context, scope, &module, prefix.as_deref(), name, depth)?;
            }
        }
        Ok(previous.is_some())
    }
}
