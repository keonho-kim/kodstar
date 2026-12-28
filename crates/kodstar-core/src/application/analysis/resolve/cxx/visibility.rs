// Purpose: C++ 네임스페이스의 분산 선언과 분리 메서드의 가시 멤버를 선택한다.
// Pattern: Scoped Lookup.
// Usage: 어휘 바인딩이 없을 때 namespace_peers가 일반 include 후보보다 먼저 호출한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/headers.rs, crates/kodstar-core/src/application/analysis/resolve/namespaces.rs.

use super::headers;
use crate::application::analysis::resolve::{FileContext, Lookup, namespaces};
use crate::domain::diagnostics::Result;
use rusqlite::{OptionalExtension, params};

// Offsets belong to one file. Entering a normal included header makes all
// of it available; a unique enclosing header supplies only its earlier text.
// UNION eliminates cycles, retaining separate proven and conditional paths.
const REACHABLE: &str = r#"WITH RECURSIVE visible(file,stop,uncertain) AS (
    SELECT ?1,?2,0
    UNION SELECT owner,position,uncertain FROM cxx_inline_owners
          WHERE file=?1 AND owner IS NOT NULL
    UNION SELECT i.target,2147483647,v.uncertain OR i.conditional OR i.inferred
          FROM visible v CROSS JOIN cxx_include_conditions i
            ON i.file=v.file AND i.scope=0 AND i.site<v.stop
          WHERE i.target IS NOT NULL AND i.target<>?1
    LIMIT 2049
) INSERT INTO cxx_visible SELECT * FROM visible"#;

// The root position changes on every call even within the same include
// interval. Always compare declarations to the actual query position.
pub(super) const VISIBLE_FILES: &str = r#"WITH visible AS NOT MATERIALIZED (
    SELECT file,CASE WHEN file=?1 THEN ?2 ELSE stop END stop,uncertain
      FROM cxx_visible
)"#;

impl Lookup<'_, '_> {
    pub(super) fn prepare_visibility(&self, file: i64, position: usize) -> Result<()> {
        if self
            .prepared
            .visibility
            .get()
            .is_some_and(|(owner, lo, hi)| owner == file && (lo..=hi).contains(&position))
        {
            return Ok(());
        }
        let c = self.connection;
        let (lo,hi)=c.cached_row(
            "SELECT coalesce((SELECT max(site)+1 FROM cxx_include_conditions WHERE file=?1 AND site<?2),0),
                    (SELECT min(site) FROM cxx_include_conditions WHERE file=?1 AND site>=?2)",
            params![file,position],|r|Ok((r.get::<_,usize>(0)?,r.get::<_,Option<usize>>(1)?)))?;
        self.prepared.visibility.set(None);
        c.cached_execute("DELETE FROM cxx_visible", [])?;
        c.cached_execute(REACHABLE, params![file, position])?;
        self.prepared
            .visibility
            .set(Some((file, lo, hi.unwrap_or(usize::MAX))));
        Ok(())
    }
}

static VISIBLE: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!(
        r#"{VISIBLE_FILES}
SELECT s.id, min(v.uncertain) OR cond.effective<>'' OR
       (SELECT count(*) FROM visible)>2048
FROM visible v CROSS JOIN symbols_rows s ON s.qualified_id=?3 AND s.file_id=v.file
CROSS JOIN symbols_rows owner ON owner.id=s.owner_id
CROSS JOIN cxx_conditions cond ON cond.id=s.id
WHERE s.start_byte<v.stop AND (v.file=?1 OR s.end_byte<=v.stop)
  AND owner.kind_value IN (SELECT id FROM atoms WHERE value IN ('module','file'))
  AND (owner.kind_value=(SELECT id FROM atoms WHERE value='module')
       OR s.name=s.qualified_id OR s.kind_value=(SELECT id FROM atoms WHERE value='module'))
  AND s.kind_value IS NOT (SELECT id FROM atoms WHERE value='macro')
  AND s.language=(SELECT id FROM atoms WHERE value='cpp')
GROUP BY s.id"#
    )
});

impl Lookup<'_, '_> {
    pub(in crate::application::analysis::resolve) fn cpp_namespace_member(
        &mut self,
        member: &str,
    ) -> Result<bool> {
        // A lexical namespace may reopen declarations from several headers.
        // Expand only one established namespace, never two competing types.
        let scope: Option<String> = self
            .connection
            .cached_row(
                "SELECT min(q.value) FROM resolution_candidates c
             CROSS JOIN symbols_rows s ON s.id=c.id CROSS JOIN atoms q ON q.id=s.qualified_id
             HAVING count(*)>0 AND min(s.qualified_id)=max(s.qualified_id)
               AND min(s.kind_value=(SELECT id FROM atoms WHERE value='module'))",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let Some(scope) = scope else { return Ok(false) };
        self.connection
            .cached_execute("DELETE FROM resolution_candidates", [])?;
        self.visible_name(&format!("{scope}::{member}"))?;
        Ok(true)
    }

    pub(in crate::application::analysis::resolve) fn cpp_peers(
        &mut self,
        context: &FileContext,
        scope: u32,
        name: &str,
    ) -> Result<bool> {
        if self.origin_file != context.id || name.is_empty() || name.contains(':') {
            return Ok(false);
        }
        if self.relation == "calls" && !self.receiver && self.detached_call(name)? {
            return Ok(true);
        }
        let module = self.cpp_enclosing_namespace(context.id, scope)?;
        // C++ searches enclosing namespaces, from innermost to outermost.
        // A global wildcard is handled by the existing include path.
        let mut prefix = module.as_deref();
        for _ in 0..32 {
            let Some(current) = prefix else { break };
            if self.visible_name(&format!("{current}::{name}"))? {
                return Ok(true);
            }
            prefix = current.rsplit_once("::").map(|(outer, _)| outer);
        }
        if headers::inline(&context.path) && (self.fact.is_none() || self.receiver) {
            return self.visible_name(name);
        }
        Ok(false)
    }

    fn cpp_enclosing_namespace(&self, file: i64, scope: u32) -> Result<Option<String>> {
        let cache = self.prepared.lexical.borrow();
        let Some(local) = cache.for_file(file) else {
            return Ok(
                namespaces::nearest_module(self.connection, file, scope)?.map(|(_, name)| name)
            );
        };
        let Some(id) = local.nearest_module(scope) else {
            return Ok(None);
        };
        Ok(Some(self.connection.cached_row(
            "SELECT a.value FROM symbols_rows s CROSS JOIN atoms a ON a.id=s.qualified_id
             WHERE s.file_id=?1 AND s.local_id=?2",
            params![file, id],
            |r| r.get(0),
        )?))
    }

    fn visible_name(&mut self, name: &str) -> Result<bool> {
        let c = self.connection;
        // Reject absent names before walking the include graph.
        let Some(id) = c
            .cached_row(
                "SELECT a.id FROM atoms a WHERE a.value=?1 AND EXISTS(
                SELECT 1 FROM symbols_rows s WHERE s.qualified_id=a.id)",
                [name],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
        else {
            return Ok(false);
        };
        let position = namespaces::cxx::cutoff(self, self.origin_file)?;
        self.prepare_visibility(self.origin_file, position as usize)?;
        let mut query = c.cached_prepare(&VISIBLE)?;
        let mut candidates = query.query(params![self.origin_file, position, id])?;
        let mut found = false;
        let mut uncertain = false;
        while let Some(row) = candidates.next()? {
            found = true;
            uncertain |= row.get::<_, bool>(1)?;
            c.cached_execute(
                "INSERT OR IGNORE INTO resolution_candidates VALUES(?1)",
                [row.get::<_, i64>(0)?],
            )?;
        }
        if !found {
            return Ok(false);
        }
        if uncertain && self.fact.is_none() {
            // An owner assignment changes symbol identity and has no
            // candidate state. Do not fall through to an unrelated root.
            c.cached_execute("DELETE FROM resolution_candidates", [])?;
            return Ok(true);
        }
        if uncertain {
            self.candidate_only = true;
            self.reason = Some("namespace depends on conditional or inferred header visibility");
        }
        self.rule = "cpp_visible_namespace";
        self.cxx_targets()?;
        Ok(true)
    }

    // Knowing the class does not prove that a feature-gated member exists.
    // cxx_conditions has already removed verified whole-header guards.
    pub(in crate::application::analysis::resolve) fn cpp_member_condition(&mut self) -> Result<()> {
        if self.relation == "calls"
            && !self.candidate_only
            && self.connection.cached_row(
                "SELECT EXISTS(SELECT 1 FROM resolution_candidates c
             CROSS JOIN cxx_conditions condition ON condition.id=c.id
             WHERE condition.effective<>'')",
                [],
                |row| row.get::<_, bool>(0),
            )?
        {
            self.candidate_only = true;
            self.reason = Some("declaration depends on a preprocessing condition");
        }
        Ok(())
    }

    fn detached_call(&mut self, name: &str) -> Result<bool> {
        let c = self.connection;
        let Some((owner, declared, qualified, position, detached, start)) = c.cached_row(
            "SELECT o.id,o.kind_value IN (SELECT id FROM atoms WHERE value IN ('class','struct','type')),
                    a.value,u.start_byte,o.kind_value=(SELECT id FROM atoms WHERE value='file'),s.start_byte
             FROM facts_rows u CROSS JOIN symbols_rows s ON s.id=u.source_id
             CROSS JOIN symbols_rows o ON o.id=s.owner_id
             CROSS JOIN atoms a ON a.id=s.syntax_qualified_name
             WHERE u.id=?1 AND u.expression=(SELECT id FROM atoms WHERE value=?2)
             AND EXISTS(SELECT 1 FROM bindings_rows b WHERE b.file_id=s.file_id
               AND b.target_local=s.local_id AND b.kind=(SELECT id FROM atoms WHERE value='owner_hint'))",
             params![self.fact,name],
             |row|Ok((row.get::<_,i64>(0)?,row.get::<_,bool>(1)?,row.get::<_,String>(2)?,row.get::<_,i64>(3)?,row.get::<_,bool>(4)?,row.get::<_,usize>(5)?)),
        ).optional()? else {return Ok(false)};
        if declared {
            let count = c.cached_execute(
                "INSERT OR IGNORE INTO resolution_candidates
                 SELECT id FROM symbols_rows WHERE owner_id=?1 AND name_key=(SELECT id FROM atoms WHERE value=?2)
                   AND kind_value IN (SELECT id FROM atoms WHERE value IN ('method','function'))",
                params![owner,name],
            )?;
            if count > 0 {
                self.rule = "cpp_implicit_member";
                self.cxx_targets()?;
                self.cpp_member_condition()?;
                return Ok(true);
            }
            return Ok(false);
        }
        let Some((prefix, _)) = qualified.rsplit_once("::") else {
            return Ok(false);
        };
        // A matching qualification on another definition is useful evidence
        // even when an enclosing class could not be established. It is not
        // sufficient to merge the two owners or claim a proven call.
        let member = format!("{prefix}::{name}");
        let count = c.cached_execute(
            "INSERT OR IGNORE INTO resolution_candidates
             SELECT s.id FROM symbols_rows s
             WHERE s.file_id=?1 AND s.qualified_id=(SELECT id FROM atoms WHERE value=?2)
               AND s.start_byte<?3 AND EXISTS(
                 SELECT 1 FROM bindings_rows b WHERE b.file_id=s.file_id AND b.target_local=s.local_id
                   AND b.kind=(SELECT id FROM atoms WHERE value='owner_hint'))",
            params![self.origin_file,member,position],
        )?;
        if count == 0 && !(detached && self.possible_header_member(prefix, &member, start)?) {
            return Ok(false);
        }
        self.rule = "cpp_possible_member";
        self.candidate_only = true;
        self.reason = Some("matching out-of-line qualifier without a proven class owner");
        Ok(true)
    }

    // A decorated class may be visible only through an inferred include.
    // Keep its method as a candidate without giving the definition an owner.
    // Includes inside the method must not supply the class declaration.
    fn possible_header_member(&self, prefix: &str, member: &str, start: usize) -> Result<bool> {
        let c = self.connection;
        let Some(id) = c
            .cached_row(
                "SELECT id FROM atoms WHERE value=?1 AND EXISTS(
                SELECT 1 FROM symbols_rows WHERE qualified_id=atoms.id)",
                [member],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
        else {
            return Ok(false);
        };
        self.prepare_visibility(self.origin_file, start)?;
        Ok(c.cached_execute(
            "INSERT OR IGNORE INTO resolution_candidates
            SELECT s.id FROM cxx_visible v CROSS JOIN symbols_rows s
              ON s.qualified_id=?1 AND s.file_id=v.file
            CROSS JOIN symbols_rows owner ON owner.id=s.owner_id
            WHERE v.file<>?2 AND s.end_byte<=v.stop AND owner.end_byte<=v.stop
              AND owner.qualified_id=(SELECT id FROM atoms WHERE value=?3)
              AND owner.kind_value IN (SELECT id FROM atoms WHERE value IN ('class','struct'))
              AND s.kind_value=(SELECT id FROM atoms WHERE value='method')
              AND s.language=(SELECT id FROM atoms WHERE value='cpp')",
            params![id, self.origin_file, prefix],
        )? > 0)
    }
}
