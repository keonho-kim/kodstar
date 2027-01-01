// Purpose: 헤더를 따라 선언 수식어와 네임스페이스 매크로의 실제 구조를 검증한다.
// Pattern: Structural Verification.
// Usage: 전체·증분 해석이 같은 지시문 구간의 증거를 한 번만 계산한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/macros/annotations.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/namespace_macros.rs.

use super::{directives::Index, visibility};
use crate::{Cancellation, domain::diagnostics::Result, infrastructure::index::cached::Sql};
use rusqlite::{OptionalExtension, params};

pub(super) fn verify(c: &Sql<'_>, index: Option<&Index>, cancel: &Cancellation) -> Result<()> {
    // The namespace pass has already checked both boundaries and resolved
    // any alias. Keep the restriction on unqualified cross-boundary calls.
    c.cached_execute(
        "INSERT OR IGNORE INTO macro_headers(binding,restricted)
        SELECT b.id,1 FROM cpp_namespace_spans p CROSS JOIN bindings_rows b
        ON b.file_id=p.file AND b.start_byte IN (p.first,p.last)
        WHERE b.kind=(SELECT id FROM atoms WHERE value='native_macro_context')
        AND b.imported_name=(SELECT id FROM atoms WHERE value='outer')",
        [],
    )?;
    let mut sites = c.cached_prepare(
        "SELECT file_id,type_name,
           CASE WHEN imported_name IN (SELECT id FROM atoms WHERE value IN ('bare-token','outer'))
                THEN (SELECT id FROM atoms WHERE value='member-specifier') ELSE imported_name END AS role,
           site,id FROM native_contexts
        WHERE imported_name IN (SELECT id FROM atoms WHERE value IN ('member-specifier','unnamed-constraint','literal-type','bare-token','outer','block-control','format-attribute'))
        AND type_name IS NOT NULL AND role IS NOT NULL AND id NOT IN (SELECT binding FROM macro_headers)
        ORDER BY file_id,type_name,imported_name,site"
    )?;
    let mut rows = sites.query([])?;
    let mut previous = None;
    let mut proof = None;
    while let Some(row) = rows.next()? {
        cancel.check()?;
        let (file, key, role, site): (i64, i64, i64, usize) =
            (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
        let window = index.map(|i| (file, key, role, i.cutoff(file, site as i64)));
        if window.is_none() || window != previous {
            let active = visibility::visible(c, index, file, key, site, Some(cancel))?;
            proof = validate(c, &active, key, role)?;
            // Uppercase type names in a declaration can occupy the grammar's
            // modifier slot. Require a unique preceding typedef, never just casing.
            if active.targets.is_empty()
                && !active.incomplete
                && c.cached_row(TYPE_AT_SITE, params![file, key, role, site], |r| {
                    r.get::<_, bool>(0)
                })?
            {
                proof = Some(true);
            }
            previous = window;
        }
        if let Some(restricted) = proof {
            c.cached_execute(
                "INSERT INTO macro_headers(binding,restricted) VALUES(?1,?2)",
                params![row.get::<_, i64>(4)?, restricted],
            )?;
        }
    }
    block_pairs(c, index, cancel)
}

// All reachable definitions must supply the expected grammatical role.
// A possible change of linkage is recorded separately from a binding-safe
// modifier. It cannot justify promoting a call to a resolved edge.
fn validate(
    c: &Sql<'_>,
    active: &visibility::Visible,
    key: i64,
    role: i64,
) -> Result<Option<bool>> {
    if active.incomplete || active.targets.is_empty() || active.targets.len() > 16 {
        return Ok(None);
    }
    if active.conditional {
        let removed = c.cached_row(
            "SELECT EXISTS(SELECT 1 FROM bindings_rows WHERE name_key=?1
              AND kind=(SELECT id FROM atoms WHERE value='native_macro_undef'))",
            [key],
            |r| r.get::<_, bool>(0),
        )?;
        if active.targets.len() == 1 || removed {
            return Ok(None);
        }
    }
    let mut restricted = active.conditional;
    for target in &active.targets {
        let linkage = c.cached_row(
            "SELECT b.imported_name<>?2 FROM symbols_rows s
             CROSS JOIN bindings_rows b ON b.file_id=s.file_id AND b.target_local=s.local_id
             WHERE s.id=?1 AND b.name_key=?3
               AND b.kind IN (SELECT id FROM atoms WHERE value IN ('native_macro_definition','native_macro_object'))
               AND (b.imported_name=?2 OR
                    (?2=(SELECT id FROM atoms WHERE value='member-specifier')
                     AND b.imported_name=(SELECT id FROM atoms WHERE value='linkage-specifier')))",
             params![target.id,role,key],|r|r.get::<_,bool>(0)).optional()?;
        let Some(linkage) = linkage else {
            return Ok(None);
        };
        restricted |= linkage;
    }
    Ok(Some(restricted))
}

// Merge nested and touching spans using one pending interval. This runs
// after header proof and before copying the snapshot to resolver workers.
pub(super) fn intervals(c: &Sql<'_>, cancel: &Cancellation) -> Result<()> {
    c.cached_execute("DELETE FROM macro_intervals", [])?;
    let mut q = c.cached_prepare(
        "SELECT b.file_id,b.start_byte,b.end_byte FROM bindings_rows b
        LEFT JOIN macro_headers h ON h.binding=b.id
        WHERE b.kind=(SELECT id FROM atoms WHERE value='native_macro_context')
        AND (h.binding IS NULL OR h.restricted) AND b.start_byte<b.end_byte
        ORDER BY b.file_id,b.start_byte",
    )?;
    let mut rows = q.query([])?;
    let mut insert = c.cached_prepare("INSERT INTO macro_intervals VALUES(?1,?2,?3)")?;
    let mut current = None::<[i64; 3]>;
    while let Some(row) = rows.next()? {
        cancel.check()?;
        let next = [row.get(0)?, row.get(1)?, row.get(2)?];
        if let Some([file, first, last]) = current {
            if file == next[0] && next[1] <= last {
                current = Some([file, first, last.max(next[2])]);
                continue;
            }
            insert.execute([file, first, last])?;
        }
        current = Some(next);
    }
    if let Some(span) = current {
        insert.execute(span)?;
    }
    Ok(())
}

// Two declarations in the same concrete compound statement share its end.
// Unknown, crossed or unmatched boundaries can never close another scope.
// Restrict these rows to candidates because visibility does not prove the
// execution of cleanup paths or the lifetime of a local outside the pair.
fn block_pairs(c: &Sql<'_>, index: Option<&Index>, cancel: &Cancellation) -> Result<()> {
    let mut q = c.cached_prepare(
        "SELECT b.file_id,b.end_byte,b.start_byte,b.id,b.type_name,b.imported_name=(SELECT id FROM atoms WHERE value='bare-token')
         FROM bindings_rows b
         WHERE b.kind=(SELECT id FROM atoms WHERE value='native_macro_context')
           AND b.imported_name IN (SELECT id FROM atoms WHERE value IN ('bare-token','statement-call'))
           AND b.type_name IN (SELECT name_key FROM bindings_rows WHERE imported_name IN
                 (SELECT id FROM atoms WHERE value IN ('scope-open','scope-close')))
         ORDER BY b.file_id,b.end_byte,b.start_byte",
    )?;
    let mut rows = q.query([])?;
    let mut previous = None;
    while let Some(row) = rows.next()? {
        cancel.check()?;
        let (file, end, at, id, key): (i64, i64, usize, i64, i64) = (
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
        );
        let active = visibility::visible(c, index, file, key, at, Some(cancel))?;
        let prior = previous.take();
        let [target] = active.targets.as_slice() else {
            continue;
        };
        if active.incomplete || target.object_like != row.get::<_, bool>(5)? {
            continue;
        }
        let role = c.cached_row("SELECT a.value FROM symbols_rows s CROSS JOIN bindings_rows b
            ON b.file_id=s.file_id AND b.target_local=s.local_id JOIN atoms a ON a.id=b.imported_name
            WHERE s.id=?1 AND b.kind IN (SELECT id FROM atoms WHERE value IN ('native_macro_object','native_macro_definition'))
            AND (NOT ?2 OR (b.type_name IS NULL AND NOT EXISTS(
                SELECT 1 FROM bindings_rows u WHERE u.name_key=b.name_key AND
                u.kind=(SELECT id FROM atoms WHERE value='native_macro_undef'))
                AND EXISTS(SELECT 1 FROM cxx_include_conditions i WHERE i.file=?3
                    AND i.target=b.file_id AND i.site<?4 AND i.scope=0 AND NOT i.conditional)))",
            params![target.id,active.conditional,file,at],|r|r.get::<_,String>(0)).optional()?;
        match role.as_deref() {
            Some("scope-open") if prior.is_none_or(|(f, e, _)| (f, e) != (file, end)) => {
                previous = Some((file, end, id))
            }
            Some("scope-close") => {
                if let Some((f, e, open)) = prior
                    && (f, e) == (file, end)
                {
                    c.cached_execute(
                        "INSERT INTO macro_headers(binding,restricted) VALUES(?1,1),(?2,1)",
                        params![open, id],
                    )?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

// Follow only unambiguous includes. The recursive set is cycle-safe and
// constrained to headers visible before this declaration.
const TYPE_AT_SITE: &str = r#"WITH RECURSIVE visible(file) AS (
 SELECT ?1 UNION
 SELECT i.target FROM visible v JOIN cxx_include_conditions i ON i.file=v.file
 WHERE i.scope=0 AND i.inferred=0 AND i.target IS NOT NULL AND (i.conditional=0 OR EXISTS(
   SELECT 1 FROM bindings_rows b WHERE b.file_id=?1 AND b.start_byte<?4
    AND b.type_name=(SELECT id FROM atoms WHERE value=substr((SELECT value FROM atoms WHERE id=?2),15))
    AND b.kind IN (SELECT id FROM atoms WHERE value IN ('parameter','field'))))
 AND (i.file<>?1 OR i.site<?4)
)
SELECT ?3=(SELECT id FROM atoms WHERE value='member-specifier') AND
 (SELECT count(*) FROM symbols_rows s JOIN visible v ON v.file=s.file_id
 WHERE s.name=(SELECT id FROM atoms WHERE value=substr((SELECT value FROM atoms WHERE id=?2),15))
 AND s.kind_value=(SELECT id FROM atoms WHERE value='type') AND s.scope_id=0
 AND (s.file_id<>?1 OR s.start_byte<?4)
 AND (s.condition IS NULL OR EXISTS(SELECT 1 FROM cxx_guards g JOIN atoms a ON a.id=s.condition WHERE g.file=s.file_id AND g.type_name=a.value)))=1"#;
