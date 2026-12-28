// Purpose: PHP class/function/constant 공간과 namespace·별칭·전역 fallback 해석.
// Pattern: Simple Module.
// Usage: lexical 해석과 명시적 PHP import marker가 호출.
// Related: crates/kodstar-core/src/application/analysis/resolve/lexical.rs, crates/kodstar-core/src/infrastructure/parse/php/imports.rs.

mod candidates;
pub(super) mod members;
pub(super) mod traits;

use crate::application::analysis::resolve::{FileContext, Lookup};
use crate::domain::diagnostics::Result;
use crate::domain::resolve::namespaces::Namespace;
use rusqlite::params;
use std::borrow::Cow;

// A plain PHP base name can only consult lexical declarations and namespaces.
// Qualified expressions, parent, and other languages can depend on earlier bases.
pub(super) fn independent_bases(c: &crate::infrastructure::index::cached::Sql<'_>) -> Result<bool> {
    Ok(c.cached_row(
        "SELECT EXISTS(SELECT 1 FROM files_rows WHERE language=(SELECT id FROM atoms WHERE value='php'))
         AND NOT EXISTS(SELECT 1 FROM relation_prior)
         AND NOT EXISTS(
           SELECT 1 FROM facts_rows f CROSS JOIN atoms a ON a.id=f.expression
           WHERE f.relation IN (SELECT id FROM atoms WHERE value IN ('inherits','implements','mixes_in'))
           AND (f.language IS NOT (SELECT id FROM atoms WHERE value='php')
             OR a.value='' OR a.value GLOB '*[^A-Za-z0-9_\\]*' OR instr(a.value,char(0))
             OR lower(a.value) IN ('self','static','parent')))",
        [], |r|r.get(0)
    )?)
}

impl Lookup<'_, '_> {
    pub(in crate::application::analysis::resolve) fn php_expression(
        &mut self,
        c: &FileContext,
        scope: u32,
        position: usize,
        raw: &str,
        depth: usize,
    ) -> Result<bool> {
        if let Some(name) = raw.strip_prefix("@php-new:") {
            let previous = self.namespace;
            self.namespace = Namespace::Types;
            let result = self.expression(c, scope, position, name, depth + 1);
            self.namespace = previous;
            result?;
            return Ok(true);
        }
        if raw.contains(['.', '(', ')', '<', '>', '{', '}']) {
            return Ok(false);
        }
        if raw.contains("::") {
            if raw.starts_with('$') {
                return Ok(false);
            }
            if self.namespace == Namespace::Types {
                self.php_absolute(c, raw)?;
            } else if let Some((receiver, member)) = raw.rsplit_once("::") {
                self.type_expression(c, scope, position, receiver, depth + 1)?;
                self.members(member)?;
            }
            return Ok(true);
        }
        if raw.starts_with('$') {
            self.reason = Some("dynamic PHP variable call has no established callable target");
            return Ok(true);
        }
        if raw.is_empty() {
            return Ok(false);
        }
        if self.namespace == Namespace::Types
            && (raw.eq_ignore_ascii_case("self")
                || raw.eq_ignore_ascii_case("static")
                || raw.eq_ignore_ascii_case("parent"))
        {
            if let Some(data) = self.prepared.lexical.borrow().for_file(c.id) {
                if let Some(id) = data.php_owner(scope) {
                    self.connection.cached_execute(
                        "INSERT OR IGNORE INTO resolution_candidates VALUES(?1)",
                        [id],
                    )?;
                }
            } else {
                self.connection.cached_execute("INSERT
                OR IGNORE INTO resolution_candidates WITH RECURSIVE parents(id,depth) AS (VALUES(?2,0)
                UNION ALL
                SELECT s.parent,p.depth+1
                FROM parents p
                CROSS JOIN scopes s ON s.file_id=?1
                AND s.local_id=p.id
                WHERE s.parent IS NOT NULL
                AND p.depth<1024)
                SELECT s.id
                FROM parents p
                CROSS JOIN symbols_rows s ON s.file_id=?1
                AND s.local_id=p.id
                WHERE s.kind_value IN (SELECT id FROM atoms WHERE value IN ('class','trait','enum'))
                ORDER BY p.depth LIMIT 1",params![c.id,scope])?;
            }
            if raw.eq_ignore_ascii_case("parent") {
                self.php_parent()?;
            } else if raw.eq_ignore_ascii_case("static") {
                self.candidate_only = true;
                self.reason = Some("PHP late static binding runtime receiver is not established");
            }
            return Ok(true);
        }
        if let Some(name) = raw.strip_prefix('\\') {
            self.php_absolute(c, name)?;
            return Ok(true);
        }
        if let Some(name) = raw.strip_prefix("namespace\\") {
            let current = self.php_namespace(c.id, scope)?;
            self.php_absolute(c, &format!("{current}::{name}"))?;
            return Ok(true);
        }
        let (first, tail) = raw
            .split_once('\\')
            .map_or((raw, None), |(a, b)| (a, Some(b)));
        let previous = self.namespace;
        if tail.is_some() {
            self.namespace = Namespace::Types;
        }
        let binding = self.binding(c, scope, position, first);
        self.namespace = previous;
        if let Some(binding) = binding? {
            if let Some(module) = binding.module {
                let path = match tail {
                    Some(t) => format!("{module}\\{t}"),
                    None => module,
                };
                if !self.php_absolute(c, &path)? {
                    self.external_target(&format!("php:import:{path}"))?;
                    self.rule = "explicit_external_import";
                }
                return Ok(true);
            }
            if binding.target.is_some() {
                self.rule = "lexical_binding";
                // Preserve SQLite's special NOCASE handling for embedded NUL.
                if !raw.contains('\0')
                    && let Some(data) = self.prepared.lexical.borrow().for_file(c.id)
                {
                    for local in data.php_targets(binding.scope, raw, self.namespace.as_str()) {
                        self.local_candidate(data, local)?;
                    }
                    return Ok(true);
                }
                self.connection.cached_execute(
                    "INSERT
                    OR IGNORE INTO resolution_candidates
                    SELECT s.id
                    FROM bindings_rows b
                    CROSS JOIN atoms n ON n.id=b.name_key
                    CROSS JOIN symbols_rows s ON s.file_id=b.file_id
                    AND s.local_id=b.target_local
                    WHERE b.file_id=?1
                    AND b.scope_id=?2
                    AND b.namespace=(SELECT id FROM atoms WHERE value=?3)
                    AND (?3 IN ('type','function')
                    AND n.value=?4 COLLATE NOCASE
                    OR ?3 NOT IN ('type','function')
                    AND n.value=?4)",
                    params![c.id, binding.scope, self.namespace.as_str(), raw],
                )?;
                return Ok(true);
            }
            self.reason = Some("PHP lexical binding has no established target");
            return Ok(true);
        }
        let current = self.php_namespace(c.id, scope)?;
        let found = if current.is_empty() {
            self.php_absolute(c, raw)?
        } else {
            self.php_absolute(c, &format!("{current}::{raw}"))?
        };
        if !found
            && tail.is_none()
            && !current.is_empty()
            && matches!(self.namespace, Namespace::Functions | Namespace::Values)
        {
            self.php_absolute(c, raw)?;
            self.rule = "php_global_fallback";
        }
        Ok(true)
    }

    fn php_parent(&self) -> Result<()> {
        self.connection
            .cached_execute("DELETE FROM resolution_members", [])?;
        self.connection.cached_execute(
            "INSERT OR IGNORE INTO resolution_members
             SELECT r.target_id FROM resolution_candidates c
             CROSS JOIN relationship_rows r ON r.source_id=c.id
             CROSS JOIN facts_rows f ON f.id=r.fact_id
             WHERE f.relation=(SELECT id FROM atoms WHERE value='inherits')
               AND r.resolution='resolved'",
            [],
        )?;
        self.use_members()
    }

    fn php_namespace(&self, file: i64, scope: u32) -> Result<String> {
        if let Some(index) = self.prepared.catalog.as_ref()
            && let Some(data) = self.prepared.lexical.borrow().for_file(file)
            && data.parent(file, scope).is_some()
        {
            let Some(local) = data.nearest_module(scope) else {
                return Ok(String::new());
            };
            if let Some(id) = data.symbol(local)
                && let Some(path) = index.module_path(id)?
            {
                return Ok(path.to_owned());
            }
        }
        Ok(
            super::namespaces::nearest_module(self.connection, file, scope)?
                .map_or_else(String::new, |m| m.1),
        )
    }

    fn php_absolute(&mut self, c: &FileContext, path: &str) -> Result<bool> {
        let path = path.trim_start_matches('\\');
        let normalized = if path.contains('\\') {
            Cow::Owned(path.replace('\\', "::"))
        } else {
            Cow::Borrowed(path)
        };
        let path = normalized.trim_start_matches("::");
        // PHP class and function names are case insensitive. For constants
        // the final segment must additionally match the original spelling.
        let indexed = match &self.prepared.catalog {
            Some(catalog) => catalog.php_global(self, c.package_id, path)?,
            None => None,
        };
        let added = if let Some(added) = indexed {
            added
        } else {
            self.connection.cached_execute(
            "INSERT OR IGNORE INTO resolution_candidates
             SELECT s.id FROM php_global_names n
             CROSS JOIN symbols_rows s ON s.id=n.id
             WHERE n.package=?1 AND n.path=?2
               AND (?3='any'
                 OR ?3='type' AND s.kind_value IN (
                     SELECT id FROM atoms WHERE value IN ('class','interface','trait','enum','type','module'))
                 OR ?3='function' AND s.kind_value=(SELECT id FROM atoms WHERE value='function')
                 OR ?3='value' AND s.kind_value=(SELECT id FROM atoms WHERE value='field')
                     AND s.name=(SELECT id FROM atoms WHERE value=?4))",
            params![c.package_id, path, self.namespace.as_str(),path.rsplit("::").next().unwrap_or(path)],
        )? > 0
        };
        self.rule = "php_namespace_binding";
        // INSERT OR IGNORE can skip a candidate a previous branch already added.
        let found = added || self.has_candidates()?;
        self.dependency(
            "php_name",
            &format!("{path}:{}", self.namespace.as_str()),
            found,
        )?;
        Ok(found)
    }

    pub(in crate::application::analysis::resolve) fn php_import_reference(
        &mut self,
        c: &FileContext,
        expression: &str,
    ) -> Result<bool> {
        let (namespace, path) = if let Some(p) = expression.strip_prefix("@php-import-type:") {
            (Namespace::Types, p)
        } else if let Some(p) = expression.strip_prefix("@php-import-function:") {
            (Namespace::Functions, p)
        } else if let Some(p) = expression.strip_prefix("@php-import-value:") {
            (Namespace::Values, p)
        } else {
            return Ok(false);
        };
        let previous = self.namespace;
        self.namespace = namespace;
        let result = self.php_absolute(c, path);
        self.namespace = previous;
        if !result? {
            self.external_target(&format!("php:import:{path}"))?;
            self.rule = "explicit_external_import";
        }
        Ok(true)
    }
}
