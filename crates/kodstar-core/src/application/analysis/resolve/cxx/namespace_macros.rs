// Purpose: 한 쌍의 객체 매크로가 감싼 C++ 함수에 한정 호출 후보만 연결한다.
// Pattern: Bounded Evidence Lookup.
// Usage: C++ 문맥 준비 시 범위를 검증하고 일반 한정 이름 조회가 실패할 때만 사용한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/macros.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/macros/lookup.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/visibility.rs.

use super::{Connection, visibility::VISIBLE_FILES};
use crate::application::analysis::resolve::{
    FileContext, Lookup,
    cxx::macros::{Active, active, directives::Index},
};
use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use rusqlite::{OptionalExtension, params};
use std::sync::LazyLock;

pub(super) fn prepare(c: &Connection, index: Option<&Index>, cancel: &Cancellation) -> Result<()> {
    c.execute_batch(
        "DELETE FROM cpp_namespace_spans;
         DELETE FROM cpp_namespace_tokens;",
    )?;
    if !c.cached_row(
        "SELECT EXISTS(SELECT 1 FROM atoms WHERE value='namespace-close')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    // An opening identifier might itself be an object-like alias. Resolve
    // its digest against macro names, then check visibility at the opening.
    let mut names = c.cached_prepare(
        "SELECT DISTINCT n.value,b.name_key FROM bindings_rows b
         CROSS JOIN symbols_rows s ON s.file_id=b.file_id AND s.local_id=b.target_local
         CROSS JOIN atoms n ON n.id=s.name
         WHERE b.kind IN (SELECT id FROM atoms WHERE value IN ('native_macro_object','native_macro_definition'))
           AND length(n.value)<=256",
    )?;
    let mut names = names.query([])?;
    while let Some(row) = names.next()? {
        cancel.check()?;
        let name = row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?;
        let digest = blake3::hash(name.as_bytes()).to_hex();
        c.cached_execute(
            "INSERT INTO cpp_namespace_tokens VALUES(?1,?2)
             ON CONFLICT(digest) DO UPDATE SET key=NULL",
            params![digest.as_str(), row.get::<_, i64>(1)?],
        )?;
    }

    // Multiple outer markers could be nested or unrelated. Only accept
    // one pair, whose definitions are visible at their respective uses.
    let mut pairs = c.cached_prepare(
        "SELECT file_id,min(start_byte),max(start_byte) FROM bindings_rows
         WHERE kind=(SELECT id FROM atoms WHERE value='native_macro_context')
           AND imported_name=(SELECT id FROM atoms WHERE value='outer')
         GROUP BY file_id HAVING count(*)=2 AND min(start_byte)<max(start_byte)",
    )?;
    let mut rows = pairs.query([])?;
    while let Some(row) = rows.next()? {
        cancel.check()?;
        let file = row.get(0)?;
        let first = row.get(1)?;
        let last = row.get(2)?;
        let Some(open) = boundary(c, index, file, first, cancel)? else {
            continue;
        };
        let Some(digest) = open.strip_prefix("namespace-open:") else {
            continue;
        };
        if boundary(c, index, file, last, cancel)?.as_deref() != Some("namespace-close") {
            continue;
        }
        if let Some(digest) = namespace(c, index, file, first, digest, cancel)? {
            c.cached_execute(
                "INSERT INTO cpp_namespace_spans VALUES(?1,?2,?3,?4)",
                params![file, first, last, digest],
            )?;
        }
    }
    c.cached_execute("DELETE FROM cpp_namespace_tokens", [])?;
    Ok(())
}

fn boundary(
    c: &Connection,
    index: Option<&Index>,
    file: i64,
    site: usize,
    cancel: &Cancellation,
) -> Result<Option<String>> {
    let key: Option<i64> = c
        .cached_row(
            "SELECT min(f.expression) FROM facts_rows f
         WHERE f.file_id=?1 AND f.start_byte=?2 AND f.scope_id=0
           AND f.relation=(SELECT id FROM atoms WHERE value='references')
           AND (f.condition IS NULL OR EXISTS(SELECT 1 FROM cxx_guards g
             WHERE g.file=f.file_id AND g.type_name=(SELECT value FROM atoms WHERE id=f.condition)))
         HAVING count(DISTINCT f.expression)=1",
            params![file, site],
            |r| r.get(0),
        )
        .optional()?;
    let Some(key) = key else { return Ok(None) };
    let Active::Unique(id) = active(c, index, file, key, site, cancel)? else {
        return Ok(None);
    };
    Ok(c.cached_row(
        "SELECT a.value FROM symbols_rows s CROSS JOIN bindings_rows b
           ON b.file_id=s.file_id AND b.target_local=s.local_id
         CROSS JOIN atoms a ON a.id=b.imported_name
         WHERE s.id=?1 AND b.kind=(SELECT id FROM atoms WHERE value='native_macro_object')",
        [id],
        |r| r.get(0),
    )
    .optional()?)
}

fn namespace(
    c: &Connection,
    index: Option<&Index>,
    file: i64,
    site: usize,
    digest: &str,
    cancel: &Cancellation,
) -> Result<Option<String>> {
    let mut digest = digest.to_owned();
    for level in 0..=1 {
        let key: Option<Option<i64>> = c
            .cached_row(
                "SELECT key FROM cpp_namespace_tokens WHERE digest=?1",
                [&digest],
                |r| r.get(0),
            )
            .optional()?;
        let Some(key) = key else {
            return Ok(Some(digest));
        };
        let Some(key) = key else { return Ok(None) };
        match active(c, index, file, key, site, cancel)? {
            Active::Missing => return Ok(Some(digest)),
            Active::Indeterminate => return Ok(None),
            Active::Unique(id) if level == 0 => {
                let alias: Option<String> = c.cached_row(
                    "SELECT substr(a.value,1,64) FROM symbols_rows s CROSS JOIN bindings_rows b
                       ON b.file_id=s.file_id AND b.target_local=s.local_id
                     CROSS JOIN atoms a ON a.id=b.module_name
                     WHERE s.id=?1 AND b.kind=(SELECT id FROM atoms WHERE value='native_macro_object')
                       AND b.imported_name IS NULL AND substr(a.value,65)=':*'",
                    [id], |r|r.get(0),
                ).optional()?;
                let Some(alias) = alias else { return Ok(None) };
                digest = alias;
            }
            Active::Unique(_) => return Ok(None),
        }
    }
    Ok(None)
}

static CANDIDATES: LazyLock<String> = LazyLock::new(|| {
    format!(
    "{VISIBLE_FILES}
     INSERT OR IGNORE INTO resolution_candidates
     SELECT s.id FROM visible v CROSS JOIN cpp_namespace_spans span ON span.file=v.file
     CROSS JOIN symbols_rows s ON s.file_id=v.file AND s.qualified_id=(SELECT id FROM atoms WHERE value=?4)
     CROSS JOIN symbols_rows owner ON owner.id=s.owner_id
     WHERE span.digest=?3 AND s.start_byte>span.first AND s.end_byte<=min(span.last,v.stop)
       AND s.kind_value=(SELECT id FROM atoms WHERE value='function')
       AND (owner.kind_value=(SELECT id FROM atoms WHERE value='module')
            OR (owner.kind_value=(SELECT id FROM atoms WHERE value='file') AND s.qualified_id=s.name))"
)
});

impl Lookup<'_, '_> {
    pub(in crate::application::analysis::resolve) fn cpp_namespace_macro(
        &mut self,
        context: &FileContext,
        scope: u32,
        position: usize,
        expression: &str,
    ) -> Result<bool> {
        if self.relation != "calls"
            || self.receiver
            || self.fact.is_none()
            || self.origin_file != context.id
            || !self.prepared.native_macros
        {
            return Ok(false);
        }
        let Some((root, rest)) = expression.trim_start_matches("::").split_once("::") else {
            return Ok(false);
        };
        if root.is_empty() || root.len() > 256 || rest.is_empty() {
            return Ok(false);
        }
        let path = expression.trim_start_matches("::");
        let mut visible = false;
        let mut count = 0;
        // A wrapper can add more than one namespace. Try only qualified
        // prefixes actually registered by a matched pair in this generation.
        for (i, _) in path.match_indices("::").take(8) {
            let tail = &path[i + 2..];
            if tail.is_empty() {
                continue;
            }
            let digest = blake3::hash(&path.as_bytes()[..i]).to_hex();
            if !self.connection.cached_row(
                "SELECT EXISTS(SELECT 1 FROM cpp_namespace_spans WHERE digest=?1)",
                [digest.as_str()],
                |r| r.get::<_, bool>(0),
            )? {
                continue;
            }
            if !visible {
                if self.binding(context, scope, position, root)?.is_some() {
                    return Ok(false);
                }
                self.prepare_visibility(context.id, position)?;
                visible = true;
            }
            count += self.connection.cached_execute(
                &CANDIDATES,
                params![context.id, position, digest.as_str(), tail],
            )?;
        }
        if count == 0 {
            return Ok(false);
        }
        self.rule = "cpp_macro_namespace";
        self.candidate_only = true;
        self.reason = Some("namespace supplied by visible macro boundaries");
        Ok(true)
    }
}
