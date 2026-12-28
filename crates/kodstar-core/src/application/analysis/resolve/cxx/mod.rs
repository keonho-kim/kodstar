// Purpose: 인덱스 include 도달과 같은 서명 선언 그룹의 디스크 수명·정체성 계산.
// Pattern: Scoped Disk Staging.
// Usage: C/C++ 타입·free function 단계가 행을 적재하고 그룹을 연결.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/types.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/functions.rs.

pub(super) mod declarations;
pub(super) mod functions;
mod overloads;
pub(super) mod types;

mod components;
mod fields;
mod headers;
pub(super) mod macros;
mod namespace_macros;
pub(super) mod providers;
mod reach;
pub(super) mod schema;
mod visibility;
mod wildcard;
use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::Result;
use crate::infrastructure::index::cached::Sql as Connection;
use rusqlite::{OptionalExtension, params};

pub(in crate::application::analysis::resolve) fn reset(
    c: &Connection,
    prepared: &mut super::prepared::Prepared<'_>,
    cancel: &Cancellation,
) -> Result<()> {
    schema::create(c)?;
    // Named guards use positive macro atom IDs. A pragma once belongs to
    // the file and cannot be disabled by any #undef.
    c.execute_batch(
        "DELETE FROM cxx_guards;
        INSERT INTO cxx_guards SELECT DISTINCT b.file_id,a.value,
            CASE WHEN b.module_name IS NULL THEN -b.file_id ELSE k.id END
          FROM bindings_rows b LEFT JOIN atoms a ON a.id=b.type_name
          LEFT JOIN atoms name ON name.id=b.module_name
          LEFT JOIN atoms k ON k.value='@native-macro:'||name.value
          WHERE b.kind=(SELECT id FROM atoms WHERE value='cxx_header_guard');",
    )?;
    c.execute_batch("CREATE TEMP TABLE IF NOT EXISTS cxx_rows(id INTEGER PRIMARY KEY,file INTEGER,identity TEXT,definition INTEGER);
        CREATE INDEX IF NOT EXISTS cxx_row_names ON cxx_rows(identity,file);
        CREATE TEMP TABLE IF NOT EXISTS cxx_assigned(id INTEGER PRIMARY KEY);
        CREATE TEMP TABLE IF NOT EXISTS cxx_component(id INTEGER PRIMARY KEY);
        DELETE FROM cxx_conflicts;")?;
    headers::prepare(c, cancel)?;
    macros::sites::prepare(c, cancel)?;
    components::prepare(c, cancel)?;
    prepared.prepare_directives(c, cancel)?;
    namespace_macros::prepare(c, prepared.directives.as_deref(), cancel)
}

// The reflexive row also marks a completely populated closure, even for a
// leaf. Every insert is a single recursive statement in this generation.
fn reach(c: &Connection, source: i64) -> Result<()> {
    c.cached_execute("INSERT OR IGNORE INTO cxx_roots VALUES(?1,?1)", [source])?;
    c.cached_execute(
        "WITH RECURSIVE reach(id) AS (SELECT ?1 UNION SELECT i.target
        FROM reach r CROSS JOIN cxx_includes i ON i.source=r.id)
        INSERT OR IGNORE INTO cxx_paths SELECT ?1,id FROM reach",
        [source],
    )?;
    Ok(())
}

pub(in crate::application::analysis::resolve) fn stage(c: &Connection) -> Result<()> {
    c.execute_batch("DELETE FROM cxx_rows; DELETE FROM cxx_assigned; DELETE FROM cxx_component;")?;
    Ok(())
}

pub(in crate::application::analysis::resolve) fn merge(
    c: &Connection,
    cancel: &Cancellation,
) -> Result<()> {
    let mut sources=c.cached_prepare("SELECT DISTINCT file FROM cxx_rows WHERE NOT EXISTS(SELECT 1 FROM cxx_reach WHERE source=file AND target=file) ORDER BY file")?;
    let mut sources = sources.query([])?;
    while let Some(row) = sources.next()? {
        cancel.check()?;
        let source: i64 = row.get(0)?;
        reach(c, source)?;
    }
    let mut roots = c.cached_prepare(
        "SELECT r.id,r.identity,f.path,NOT EXISTS(
          SELECT 1 FROM cxx_rows other WHERE other.identity=r.identity AND other.id<>r.id)
        FROM cxx_rows r CROSS JOIN files_rows f ON f.id=r.file ORDER BY r.id",
    )?;
    let mut roots = roots.query([])?;
    while let Some(row) = roots.next()? {
        cancel.check()?;
        let root: i64 = row.get(0)?;
        if row.get::<_, bool>(3)? {
            let identity = row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
            let anchor = row.get_ref(2)?.as_blob().map_err(rusqlite::Error::from)?;
            c.cached_execute(
                "UPDATE symbols_rows SET resolved_key=NULLIF(?1,syntax_key) WHERE id=?2",
                params![component_key(identity, anchor).as_bytes(), root],
            )?;
            continue;
        }
        let assigned: bool = c.cached_row(
            "SELECT EXISTS(SELECT 1 FROM cxx_assigned WHERE id=?1)",
            [root],
            |r| r.get(0),
        )?;
        if assigned {
            continue;
        }
        c.cached_execute("DELETE FROM cxx_component", [])?;
        c.cached_execute("WITH RECURSIVE connected(id,file,identity) AS (
            SELECT id,file,identity FROM cxx_rows WHERE id=?1
            UNION SELECT b.id,b.file,b.identity FROM connected a JOIN cxx_rows b ON b.identity=a.identity
            WHERE b.file=a.file OR EXISTS(SELECT 1 FROM cxx_reach r WHERE (r.source=a.file AND r.target=b.file) OR (r.source=b.file AND r.target=a.file))
          ) INSERT INTO cxx_component SELECT id FROM connected",[root])?;
        c.cached_execute("INSERT INTO cxx_assigned SELECT id FROM cxx_component", [])?;
        let definitions: u64 = c.cached_row(
            "SELECT SUM(r.definition) FROM cxx_component m CROSS JOIN cxx_rows r ON m.id=r.id",
            [],
            |r| r.get(0),
        )?;
        if definitions > 1 {
            c.cached_execute(
                "INSERT INTO cxx_conflicts SELECT id,?1 FROM cxx_component",
                [root],
            )?;
            continue;
        }
        let (identity,anchor):(String,Vec<u8>)=c.cached_row("SELECT r.identity,f.path FROM cxx_component m CROSS JOIN cxx_rows r ON m.id=r.id CROSS JOIN files_rows f ON f.id=r.file ORDER BY r.definition,f.path,r.id LIMIT 1",[],|r|Ok((r.get(0)?,r.get(1)?)))?;
        c.cached_execute(
            "UPDATE symbols_rows SET resolved_key=NULLIF(?1,syntax_key) WHERE id IN (SELECT id FROM cxx_component)",
            [component_key(&identity,&anchor).as_bytes()],
        )?;
    }
    Ok(())
}

fn component_key(identity: &str, anchor: &[u8]) -> blake3::Hash {
    let mut hash = blake3::Hasher::new();
    hash.update(b"cxx-include-component");
    for part in [identity.as_bytes(), anchor] {
        hash.update(&(part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    hash.finalize()
}

impl crate::application::analysis::resolve::Lookup<'_, '_> {
    pub(in crate::application::analysis::resolve) fn visible_include(
        &self,
        file: i64,
        scope: u32,
        module: &str,
    ) -> Result<Option<(bool, Option<i64>, bool)>> {
        // An include fact refers to its own site. Other uses can only see
        // earlier directives. A completed imported file has its own offsets.
        if scope == 0
            && self.fact.is_some()
            && let Some(position) = self.position
            && let Some(index) = &self.prepared.headers
            && let Some(catalog) = &self.prepared.catalog
        {
            let Some(key) = catalog.term(|value| value.cmp(module))? else {
                return Ok(None);
            };
            let local = file == self.origin_file;
            return Ok(index.at(
                file,
                i64::from(key),
                if local { position } else { i32::MAX as usize },
                local && self.relation == "includes",
            ));
        }
        let site = self
            .connection
            .cached_row(
                "WITH location(pos) AS (
                SELECT CASE WHEN ?1<>?4 THEN 2147483647
                WHEN ?5 IS NOT NULL THEN (SELECT start_byte FROM facts_rows WHERE id=?5)
                ELSE (SELECT start_byte FROM symbols_rows WHERE id=?6 AND file_id=?1) END
             )
             SELECT conditional,target,inferred FROM location CROSS JOIN cxx_include_conditions
             WHERE file=?1 AND scope=?2 AND module=(SELECT id FROM atoms WHERE value=?3)
               AND site<=pos AND (NOT ?7 OR site=pos)
             ORDER BY (conditional OR inferred),site DESC LIMIT 1",
                params![
                    file,
                    scope,
                    module,
                    self.origin_file,
                    self.fact,
                    self.source,
                    self.relation == "includes" && file == self.origin_file
                ],
                |r| {
                    Ok((
                        r.get::<_, bool>(0)?,
                        r.get::<_, Option<i64>>(1)?,
                        r.get::<_, bool>(2)?,
                    ))
                },
            )
            .optional()?;
        // Ownership preparation has no fact to carry a candidate flag.
        Ok(site.filter(|&(conditional, _, inferred)| {
            self.fact.is_some() || !(conditional || inferred)
        }))
    }

    pub(in crate::application::analysis::resolve) fn cxx_include(
        &mut self,
        context: &crate::application::analysis::resolve::FileContext,
        scope: u32,
        module: &str,
        imported: Option<&str>,
    ) -> Result<bool> {
        let c = self.connection;
        // The include fact owns the path dependency; the scope lookup
        // already records this name (including misses) for the consumer.
        let implicit = self.fact.is_some()
            && !self.prepared.module_exports
            && imported.is_some_and(|n| !matches!(n, "*" | "default") && !n.contains("::"));
        let Some((conditional, target, inferred)) =
            self.visible_include(context.id, scope, module)?
        else {
            if !implicit {
                self.dependency("module", &format!("{}:{module}", context.package), false)?;
            }
            return Ok(true);
        };
        if conditional {
            self.candidate_only = true;
            self.reason = Some("include has an unevaluated preprocessing condition");
        }
        if inferred
            && (imported.is_none_or(|n| n == "*" || n == "default" || n.contains("::"))
                || self.prepared.module_exports)
        {
            self.candidate_only = true;
            self.reason = Some(headers::UNVERIFIED);
        }
        // Only simple C/C++ names can bypass the generic module frame.
        let Some(name) = imported.filter(|n| !matches!(*n, "*" | "default") && !n.contains("::"))
        else {
            return Ok(false);
        };
        if self.prepared.module_exports
            || !matches!(
                self.language,
                crate::domain::languages::Language::C | crate::domain::languages::Language::Cpp
            )
        {
            return Ok(false);
        }

        let Some(target) = target else {
            self.reason
                .get_or_insert("configured or explicit local module target is not indexed");
            return Ok(true);
        };
        if !c.cached_row(
            "SELECT EXISTS(SELECT 1 FROM cxx_reach WHERE source=?1 AND target=?1)",
            [target],
            |r| r.get::<_, bool>(0),
        )? {
            reach(c, target)?;
        }
        let found=c.cached_execute("INSERT OR IGNORE INTO resolution_candidates
             SELECT s.id FROM symbols_rows s CROSS JOIN cxx_reach r ON r.source=?1 AND r.target=s.file_id
             CROSS JOIN symbols_rows o ON o.id=s.owner_id
             WHERE s.name_key=(SELECT id FROM atoms WHERE value=?2) AND s.name=s.name_key
             AND s.kind_value IS NOT (SELECT id FROM atoms WHERE value='macro')
             AND o.kind_value=(SELECT id FROM atoms WHERE value='file')",params![target,name])?;
        if found == 0 {
            self.rule = "explicit_module_export";
        } else {
            if inferred {
                self.candidate_only = true;
                self.reason = Some(headers::UNVERIFIED);
            }
            self.cxx_targets()?;
            self.cpp_member_condition()?;
        }
        Ok(true)
    }

    pub(in crate::application::analysis::resolve) fn cxx_included_modules(
        &self,
        depth: usize,
    ) -> Result<()> {
        let c = self.connection;
        let mut sources = c.cached_prepare(
            "SELECT id FROM resolution_modules WHERE depth=?1
            AND NOT EXISTS(SELECT 1 FROM cxx_reach WHERE source=id AND target=id)",
        )?;
        let mut rows = sources.query([depth])?;
        while let Some(row) = rows.next()? {
            reach(c, row.get(0)?)?;
        }
        c.cached_execute(
            "INSERT OR IGNORE INTO resolution_modules SELECT ?1,r.target
            FROM resolution_modules m CROSS JOIN cxx_reach r ON r.source=m.id WHERE m.depth=?1",
            [depth],
        )?;
        Ok(())
    }
    pub(in crate::application::analysis::resolve) fn cxx_targets(&self) -> Result<()> {
        use crate::domain::{languages::Language, resolve::namespaces::Namespace};
        if !matches!(self.language, Language::C | Language::Cpp) {
            return Ok(());
        }
        // Include lookup selects symbols directly and can bypass lexical
        // namespaces. In C a tag must never become a callable candidate.
        if self.language == Language::C && self.namespace != Namespace::Any {
            self.connection.cached_execute(
                "DELETE FROM resolution_candidates WHERE EXISTS (
                     SELECT 1 FROM symbols_rows s WHERE s.id=resolution_candidates.id
                     AND (s.kind_value IN (SELECT id FROM atoms
                        WHERE value IN ('struct','class','enum','type'))) <> ?1)",
                [self.namespace == Namespace::Types],
            )?;
        }
        self.connection.cached_execute("INSERT OR IGNORE INTO resolution_candidates
            SELECT b.id FROM resolution_candidates c CROSS JOIN cxx_conflicts a ON c.id=a.id CROSS JOIN cxx_conflicts b ON b.component=a.component",[])?;
        Ok(())
    }
}
