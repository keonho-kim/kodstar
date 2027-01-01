// Purpose: module 파일 후보를 요청한 namespace 소유 범위로 제한.
// Pattern: Simple Module.
// Usage: module_files가 정규화한 module 이름과 depth를 전달.
// Related: crates/kodstar-core/src/application/analysis/resolve/modules/mod.rs, crates/kodstar-core/src/application/analysis/resolve/modules/exports.rs.

use crate::application::analysis::resolve::{FileContext, Lookup};
use crate::domain::diagnostics::Result;
use crate::domain::languages::Language;
use crate::infrastructure::index::cached::Sql as Connection;
use rusqlite::{OptionalExtension, params};

pub(super) mod csharp;
pub(super) mod cxx;
#[cfg(test)]
mod tests;

pub(super) fn prepare_paths(connection: &Connection) -> Result<()> {
    super::swift::reset(connection)?;
    // A declaration can establish a namespace even in a non-analyzed file.
    // Rust reads this table directly as a list of importable providers.
    connection.execute_batch(
        "DELETE FROM namespace_paths;
         INSERT INTO namespace_paths
         SELECT s.language_id,f.package_id,
             CASE WHEN s.language='rust' THEN f.module||'::'||replace(s.qualified_name,'r#','')
                  ELSE replace(replace(s.qualified_name,'.','::'),char(92),'::') END,
             f.id,s.id,f.status_id IS (SELECT id FROM atoms WHERE value='analyzed')
         FROM symbols s JOIN files f ON f.id=s.file_id
         WHERE s.kind_id=(SELECT id FROM atoms WHERE value='module')
           AND s.language_id IN (SELECT id FROM atoms WHERE value IN ('rust','csharp','php','elixir'))
           AND (s.language<>'rust' OR f.status_id=(SELECT id FROM atoms WHERE value='analyzed'));",
    )?;
    referenced_namespaces(connection)
}

fn referenced_namespaces(c: &Connection) -> Result<()> {
    use crate::infrastructure::cache::paths::{cache_key, path_from_bytes};
    let mut q = c.cached_prepare(
        "SELECT f.path,m.value FROM bindings_rows b
         JOIN files_rows f ON f.id=b.file_id JOIN atoms m ON m.id=b.module_name
         WHERE b.kind=(SELECT id FROM atoms WHERE value='dotnet_reference')",
    )?;
    let mut refs = q.query([])?;
    let mut root = None;
    while let Some(row) = refs.next()? {
        let source = path_from_bytes(&row.get::<_, Vec<u8>>(0)?)?;
        if source.extension().is_none_or(|ext| ext != "csproj") {
            continue;
        }
        let raw: String = row.get(1)?;
        if raw.contains(['$', '*', '?', ';', '@', '%']) {
            continue;
        }
        let Some(target) = source
            .parent()
            .and_then(|p| super::indexed_paths::normalize(p, &raw.replace('\\', "/")))
        else {
            continue;
        };
        if target.extension().is_none_or(|ext| ext != "csproj") || source == target {
            continue;
        }
        let base = match &root {
            Some(path) => path,
            None => root.insert(path_from_bytes(
                &crate::infrastructure::index::metadata::root(c)?,
            )?),
        };
        // Materialize only declarations owned by the referenced assembly. Do
        // not forward an already imported namespace through another project.
        c.cached_execute("INSERT OR IGNORE INTO namespace_paths
            SELECT n.language,p.id,n.name,n.file_id,n.owner_id,n.analyzed
            FROM atoms p JOIN namespace_paths n JOIN files_rows f ON f.id=n.file_id AND f.package=n.package
            WHERE p.value=?1 AND n.language=(SELECT id FROM atoms WHERE value='csharp')
             AND n.package=(SELECT id FROM atoms WHERE value=?2)",
             params![cache_key(&base.join(source)),cache_key(&base.join(target))])?;
    }
    Ok(())
}

pub(super) fn jvm_tables(c: &Connection<'_>) -> Result<()> {
    c.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS resolution_jvm(
            language INTEGER,package INTEGER,module INTEGER,name INTEGER,id INTEGER,
            declared INTEGER,importable INTEGER,
            PRIMARY KEY(language,package,module,name,id)) WITHOUT ROWID;
        CREATE TEMP TABLE IF NOT EXISTS resolution_jvm_files(
            language INTEGER,package INTEGER,module INTEGER,id INTEGER,
            PRIMARY KEY(language,package,module,id)) WITHOUT ROWID;",
    )?;
    Ok(())
}

// Build after owner resolution. Package peers include module-owned declarations
// and partial files, while imports see only file-owned, analyzed declarations.
pub(super) fn prepare_jvm(c: &Connection<'_>) -> Result<()> {
    let needed: bool = c.cached_row(
        "SELECT EXISTS(SELECT 1 FROM files_rows WHERE language IN
          (SELECT id FROM atoms WHERE value IN ('java','kotlin')))",
        [],
        |r| r.get(0),
    )?;
    if !needed {
        return Ok(());
    }
    jvm_tables(c)?;
    c.execute_batch(
        "DELETE FROM resolution_jvm;
         INSERT INTO resolution_jvm
         SELECT f.language,f.package,f.module,s.name_key,s.id,f.declared_module,
                o.kind_value=(SELECT id FROM atoms WHERE value='file')
                AND f.status=(SELECT id FROM atoms WHERE value='analyzed')
         FROM files_rows f CROSS JOIN symbols_rows s ON s.file_id=f.id
         CROSS JOIN symbols_rows o ON o.id=s.owner_id
         WHERE f.language IN (SELECT id FROM atoms WHERE value IN ('java','kotlin'))
           AND o.kind_value IN (SELECT id FROM atoms WHERE value IN ('file','module'));

         DELETE FROM resolution_jvm_files;
         INSERT INTO resolution_jvm_files
         SELECT f.language,f.package,f.module,s.id
         FROM files_rows f CROSS JOIN symbols_rows s ON s.file_id=f.id
         WHERE f.language IN (SELECT id FROM atoms WHERE value IN ('java','kotlin'))
           AND f.status=(SELECT id FROM atoms WHERE value='analyzed')
           AND s.kind_value=(SELECT id FROM atoms WHERE value='file');",
    )?;
    super::modules::jvm::prepare_stars(c)
}

pub(super) fn nearest_module(
    c: &Connection,
    file: i64,
    scope: u32,
) -> Result<Option<(u32, String)>> {
    Ok(c.cached_row("WITH RECURSIVE parents(id,depth) AS (
        SELECT ?2,0 UNION ALL SELECT s.parent,p.depth+1 FROM scopes s JOIN parents p ON s.local_id=p.id
        WHERE s.file_id=?1 AND s.parent IS NOT NULL AND p.depth<1024
      ) SELECT n.local_id,n.qualified_name FROM parents p CROSS JOIN symbols n ON n.local_id=p.id
        WHERE n.file_id=?1 AND n.kind='module' ORDER BY p.depth LIMIT 1",params![file,scope],|r|Ok((r.get(0)?,r.get(1)?))).optional()?)
}

impl Lookup<'_, '_> {
    pub(super) fn package_peers(&self, context: &FileContext, name: &str) -> Result<bool> {
        if matches!(
            context.language,
            Language::Go | Language::Kotlin | Language::Scala
        ) && context.declared_namespace.is_empty()
        {
            return Ok(false);
        }
        if self.language == Language::Scala
            && context.language == Language::Scala
            && context.input_format == Some(Language::Scala)
            && self.fact.is_some()
        {
            return self.scala_peers(context, name);
        }
        if let Some(index) = &self.prepared.catalog
            && self.language == context.language
            && matches!(
                context.language,
                Language::Java | Language::Kotlin | Language::Go | Language::Swift
            )
        {
            return index.package_peers(self.connection, context, name);
        }
        if self.jvm_lookup(context) {
            let inserted = self.connection.cached_execute(
                "INSERT OR IGNORE INTO resolution_candidates
                 SELECT id FROM resolution_jvm WHERE language=(SELECT id FROM atoms WHERE value=?1)
                   AND package=?2 AND module=(SELECT id FROM atoms WHERE value=?3)
                   AND name=(SELECT id FROM atoms WHERE value=?4)
                   AND declared=(SELECT id FROM atoms WHERE value=?5)",
                params![
                    context.language.as_str(),
                    context.package_id,
                    context.module,
                    name,
                    context.declared_namespace
                ],
            )?;
            return Ok(inserted > 0);
        }
        let count = self.connection.cached_execute(
            "INSERT OR IGNORE INTO resolution_candidates
             SELECT s.id FROM symbols_rows s
             CROSS JOIN symbols_rows o ON o.id=s.owner_id
             CROSS JOIN files_rows f ON f.id=s.file_id
             WHERE s.name_key=(SELECT id FROM atoms WHERE value=?1)
               AND o.kind_value IN (SELECT id FROM atoms WHERE value IN ('file','module'))
               AND f.package=?2 AND f.module=(SELECT id FROM atoms WHERE value=?3)
               AND f.language=(SELECT id FROM atoms WHERE value=?4)
               AND f.declared_module=(SELECT id FROM atoms WHERE value=?5)",
            params![
                name,
                context.package_id,
                context.module,
                context.language.as_str(),
                context.declared_namespace
            ],
        )?;
        self.scala_targets()?;
        if self.language == Language::Scala {
            return Ok(self.connection.cached_row(
                "SELECT EXISTS(SELECT 1 FROM resolution_candidates)",
                [],
                |r| r.get(0),
            )?);
        }
        Ok(count > 0)
    }

    pub(super) fn namespace_files(
        &self,
        context: &FileContext,
        module: &str,
        depth: usize,
    ) -> Result<()> {
        if !matches!(
            context.language,
            Language::Rust | Language::Cpp | Language::CSharp | Language::Php | Language::Elixir
        ) {
            return Ok(());
        }
        if context.language == Language::Cpp
            && (module.contains('.') || module.contains('/') || module.contains('@'))
        {
            return Ok(());
        }
        let normalized = module.replace(['.', '\\'], "::");
        if context.language == Language::Cpp {
            cxx::owners(
                self.connection,
                context.id,
                &context.package,
                &normalized,
                cxx::cutoff(self, context.id)?,
                depth,
            )?;
        } else {
            self.connection.cached_execute(
                "INSERT OR IGNORE INTO resolution_module_owners
            SELECT ?4,file_id,owner_id FROM namespace_paths
            WHERE language=(SELECT id FROM atoms WHERE value=?1)
              AND package=(SELECT id FROM atoms WHERE value=?2) AND name=?3 AND analyzed",
                params![
                    context.language.as_str(),
                    context.package,
                    normalized,
                    depth
                ],
            )?;
        }
        self.connection.cached_execute("INSERT OR IGNORE INTO resolution_modules SELECT depth,file_id FROM resolution_module_owners WHERE depth=?1",[depth])?;
        Ok(())
    }

    pub(super) fn namespace_peers(
        &mut self,
        context: &FileContext,
        scope: u32,
        name: &str,
    ) -> Result<bool> {
        if context.language == Language::Cpp {
            return self.cpp_peers(context, scope, name);
        }
        if !matches!(context.language, Language::CSharp | Language::Php) {
            return Ok(false);
        }
        let count=self.connection.cached_execute("WITH RECURSIVE parents(id,depth) AS (
            SELECT ?2,0 UNION ALL SELECT s.parent,p.depth+1 FROM scopes s JOIN parents p ON s.local_id=p.id
            WHERE s.file_id=?1 AND s.parent IS NOT NULL AND p.depth<1024
          ), nearest(name) AS (
            SELECT replace(replace(n.qualified_name,'.','::'),char(92),'::') FROM parents p CROSS JOIN symbols n ON n.local_id=p.id
            WHERE n.file_id=?1 AND n.kind='module' ORDER BY p.depth LIMIT 1
          ) INSERT OR IGNORE INTO resolution_candidates
            SELECT s.id FROM symbols s JOIN symbols n ON n.id=s.owner_id JOIN files f ON f.id=s.file_id
            WHERE s.name_key_id=(SELECT id FROM atoms WHERE value=?5)
              AND s.language_id=(SELECT id FROM atoms WHERE value=?3)
              AND f.package_id=(SELECT id FROM atoms WHERE value=?4)
              AND (n.kind='module' AND replace(replace(n.qualified_name,'.','::'),char(92),'::') IN (SELECT name FROM nearest)
                   OR n.kind='file' AND NOT EXISTS(SELECT 1 FROM nearest))",
            params![context.id,scope,context.language.as_str(),context.package,name])?;
        Ok(count > 0)
    }

    pub(super) fn package_exists(&self, context: &FileContext, module: &str) -> Result<bool> {
        Ok(self.connection.cached_row(
            "SELECT EXISTS(SELECT 1 FROM files_rows
             WHERE language=(SELECT id FROM atoms WHERE value=?1) AND package=?2
               AND module=(SELECT id FROM atoms WHERE value=?3)
               AND status=(SELECT id FROM atoms WHERE value='analyzed'))",
            params![context.language.as_str(), context.package_id, module],
            |r| r.get(0),
        )?)
    }

    pub(super) fn declared_namespace(&self, context: &FileContext, name: &str) -> Result<bool> {
        if context.language == Language::Swift {
            return Ok(self.connection.cached_row(
                "SELECT EXISTS(SELECT 1 FROM bindings_rows WHERE file_id=?1
                  AND kind=(SELECT id FROM atoms WHERE value='import')
                  AND name=(SELECT id FROM atoms WHERE value='*')
                  AND module_name=(SELECT id FROM atoms WHERE value=?2))",
                params![context.id, name],
                |r| r.get(0),
            )?);
        }
        if matches!(context.language, Language::Kotlin | Language::Java) {
            return self.package_exists(context, &name.replace("::", "."));
        }
        if !matches!(
            context.language,
            Language::CSharp | Language::Php | Language::Cpp | Language::Elixir
        ) {
            return Ok(false);
        }
        let name = name.replace(['.', '\\'], "::");
        if context.language == Language::Cpp {
            return cxx::declared(
                self.connection,
                context.id,
                &context.package,
                &name,
                cxx::cutoff(self, context.id)?,
            );
        }
        Ok(self.connection.cached_row(
            "SELECT EXISTS(SELECT 1 FROM namespace_paths
             WHERE language=(SELECT id FROM atoms WHERE value=?1)
               AND package=?2 AND name=?3)",
            params![context.language.as_str(), context.package_id, name],
            |r| r.get(0),
        )?)
    }
}
