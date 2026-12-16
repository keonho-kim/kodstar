// Purpose: Lisp reader package 기준 전역·명시적 package 이름 조회.
// Pattern: Simple Module.
// Usage: lexical 해석이 지역 binding 이후 호출.
// Related: crates/kodstar-core/src/application/analysis/resolve/lexical.rs, crates/kodstar-core/src/infrastructure/parse/lisp/packages.rs.

pub(super) mod methods;

use crate::application::analysis::resolve::{FileContext, Lookup};
use crate::domain::diagnostics::Result;
use rusqlite::params;

impl Lookup<'_, '_> {
    fn lisp_reader_package(&self, context: &FileContext, scope: u32) -> Result<String> {
        Ok(self.connection.cached_row(
            "WITH RECURSIVE parents(id,depth) AS (VALUES(?2,0)
            UNION ALL
            SELECT s.parent,p.depth+1
            FROM parents p
            JOIN scopes s ON s.file_id=?1
            AND s.local_id=p.id
            WHERE s.parent IS NOT NULL
            AND p.depth<1024)
            SELECT b.module_name
            FROM parents p
            JOIN bindings b ON b.file_id=?1
            AND b.scope_id=p.id
            AND b.kind='lisp_scope_package'
            ORDER BY p.depth LIMIT 1",
            params![context.id, scope],
            |r| r.get(0),
        )?)
    }

    pub(in crate::application::analysis::resolve) fn lisp_global(
        &mut self,
        context: &FileContext,
        scope: u32,
        key: &str,
    ) -> Result<()> {
        let package = self.lisp_reader_package(context, scope)?;
        self.lisp_package_candidates(context, &package, key, false)?;
        if !self.lisp_found()?
            && crate::application::analysis::resolve::builtins::builtin(
                context.language,
                key,
                self.relation,
            )
        {
            self.external_target(&format!("builtin:commonlisp:{key}"))?;
            self.rule = "language_builtin";
        }
        Ok(())
    }

    pub(in crate::application::analysis::resolve) fn lisp_qualified(
        &mut self,
        context: &FileContext,
        scope: u32,
        position: usize,
        package: &str,
        symbol: &str,
        external_only: bool,
    ) -> Result<()> {
        if !external_only && package == self.lisp_reader_package(context, scope)? {
            return self.bare(context, scope, position, symbol, 0);
        }
        self.lisp_package_candidates(
            context,
            package,
            &context.language.lookup_key(symbol),
            external_only,
        )
    }

    fn lisp_package_candidates(
        &mut self,
        context: &FileContext,
        package: &str,
        key: &str,
        external_only: bool,
    ) -> Result<()> {
        self.connection.cached_execute(
            ACCESSIBLE,
            params![
                context.package,
                package,
                key,
                external_only,
                self.namespace.as_str()
            ],
        )?;
        let found = self.lisp_found()?;
        self.dependency(
            "lisp_package_name",
            &format!("{package}:{key}:{}", self.namespace.as_str()),
            found,
        )?;
        self.rule = "lisp_package_binding";
        if !found {
            self.reason = Some("no matching definition in the statically declared Lisp package");
        }
        Ok(())
    }

    fn lisp_found(&self) -> Result<bool> {
        Ok(self.connection.cached_row(
            "SELECT EXISTS(SELECT 1 FROM resolution_candidates)",
            [],
            |r| r.get(0),
        )?)
    }

    pub(in crate::application::analysis::resolve) fn lisp_package_reference(
        &mut self,
        context: &FileContext,
        package: &str,
    ) -> Result<()> {
        self.connection.cached_execute("INSERT OR IGNORE INTO resolution_candidates SELECT s.id FROM bindings b JOIN symbols s ON s.file_id=b.file_id AND s.local_id=b.target_local JOIN files f ON f.id=b.file_id WHERE b.kind='lisp_pkg_def' AND b.module_name=?1 AND f.package=?2",params![package,context.package])?;
        let found = self.lisp_found()?;
        self.dependency("lisp_package", package, found)?;
        self.rule = "lisp_package_declaration";
        if !found {
            self.external_target(&format!("lisp-package:{package}"))?;
        }
        Ok(())
    }
}

pub(super) const PACKAGES: &str = r#"CREATE TEMP TABLE IF NOT EXISTS lisp_package_alias(project TEXT,alias TEXT,package TEXT,PRIMARY KEY(project,alias,package));
DELETE FROM lisp_package_alias;
INSERT OR IGNORE INTO lisp_package_alias
SELECT f.package,b.module_name,b.module_name FROM bindings b JOIN files f ON f.id=b.file_id
WHERE b.kind IN ('lisp_pkg_def','lisp_scope_package');
INSERT OR IGNORE INTO lisp_package_alias
SELECT f.package,b.imported_name,b.module_name FROM bindings b JOIN files f ON f.id=b.file_id
WHERE b.kind='lisp_pkg_nickname';

CREATE TEMP TABLE IF NOT EXISTS lisp_package_defs(project TEXT,package TEXT,name TEXT,namespace TEXT,id INTEGER,PRIMARY KEY(project,package,name,namespace,id));
DELETE FROM lisp_package_defs;
INSERT OR IGNORE INTO lisp_package_defs
SELECT f.package,COALESCE(a.package,p.module_name),b.name_key,b.namespace,s.id
FROM bindings b JOIN files f ON f.id=b.file_id
JOIN symbols s ON s.file_id=b.file_id AND s.local_id=b.target_local
JOIN bindings p ON p.file_id=b.file_id AND p.scope_id=b.scope_id AND p.kind='lisp_scope_package'
LEFT JOIN lisp_package_alias a ON a.project=f.package AND a.alias=p.module_name
WHERE b.kind IN ('lisp_global_function','lisp_global_type','lisp_global_value');

CREATE TEMP TABLE IF NOT EXISTS lisp_package_options(project TEXT,package TEXT,kind TEXT,name TEXT,target TEXT,PRIMARY KEY(project,package,kind,name,target));
DELETE FROM lisp_package_options;
INSERT OR IGNORE INTO lisp_package_options
SELECT f.package,b.module_name,b.kind,b.imported_name,COALESCE(b.type_name,'')
FROM bindings b JOIN files f ON f.id=b.file_id
WHERE b.kind IN ('lisp_pkg_export','lisp_pkg_shadow','lisp_pkg_intern','lisp_pkg_import','lisp_pkg_shadowing_import','lisp_pkg_use');"#;

const ACCESSIBLE: &str = r#"INSERT OR IGNORE INTO resolution_candidates
WITH RECURSIVE
search(package,external_only,depth) AS (
  SELECT COALESCE(a.package,?2),?4,0 FROM (SELECT 1) seed
  LEFT JOIN lisp_package_alias a ON a.project=?1 AND a.alias=?2
  UNION
  SELECT COALESCE(a.package,CASE WHEN o.kind='lisp_pkg_use' THEN o.name ELSE o.target END),
         o.kind='lisp_pkg_use',p.depth+1
  FROM search p JOIN lisp_package_options o ON o.project=?1 AND o.package=p.package
  LEFT JOIN lisp_package_alias a ON a.project=?1
    AND a.alias=CASE WHEN o.kind='lisp_pkg_use' THEN o.name ELSE o.target END
  WHERE p.depth<32
    AND (p.external_only=0 OR EXISTS(SELECT 1 FROM lisp_package_options e WHERE e.project=?1 AND e.package=p.package AND e.kind='lisp_pkg_export' AND e.name=?3))
    AND NOT EXISTS(SELECT 1 FROM lisp_package_defs d WHERE d.project=?1 AND d.package=p.package AND d.name=?3)
    AND (o.kind IN ('lisp_pkg_import','lisp_pkg_shadowing_import') AND o.name=?3
      OR o.kind='lisp_pkg_use'
        AND NOT EXISTS(SELECT 1 FROM lisp_package_options e WHERE e.project=?1 AND e.package=p.package AND e.name=?3 AND e.kind IN ('lisp_pkg_shadow','lisp_pkg_intern','lisp_pkg_import','lisp_pkg_shadowing_import')))
)
SELECT d.id FROM search p JOIN lisp_package_defs d ON d.project=?1 AND d.package=p.package AND d.name=?3
WHERE (?5='any' OR d.namespace=?5)
  AND (p.external_only=0 OR EXISTS(SELECT 1 FROM lisp_package_options e WHERE e.project=?1 AND e.package=p.package AND e.kind='lisp_pkg_export' AND e.name=?3));"#;
