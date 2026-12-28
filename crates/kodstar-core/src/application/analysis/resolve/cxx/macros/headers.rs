// Purpose: 전처리기 분기와 별칭이 동일한 C 함수 머리를 보장하는지 검증한다.
// Pattern: Evidence Guard.
// Usage: 매크로 진단 준비 단계에서 검증된 래퍼만 기록한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/macros/headers.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/macros/visibility.rs.

use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use crate::infrastructure::index::cached::Sql;
use rusqlite::{OptionalExtension, params};

// A file-level NAME(id) { ... } can be treated like an ordinary C body only
// when all active alternatives supply the same scope boundary.
// Recompute the proof each generation, including after header-only edits.
pub(super) fn verify(
    c: &Sql<'_>,
    index: Option<&super::directives::Index>,
    cancel: &Cancellation,
) -> Result<()> {
    c.cached_execute("DELETE FROM macro_headers", [])?;
    let mut sites = c.cached_prepare(
        "SELECT id,file_id,module_name,start_byte FROM bindings_rows
        WHERE kind=(SELECT id FROM atoms WHERE value='native_macro_context')
          AND module_name IS NOT NULL
          AND EXISTS(SELECT 1 FROM atoms WHERE value='function-header')",
    )?;
    let mut rows = sites.query([])?;
    while let Some(row) = rows.next()? {
        cancel.check()?;
        let found = super::visibility::visible(
            c,
            index,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            Some(cancel),
        )?;
        if found.incomplete {
            continue;
        }
        let site: i64 = row.get(0)?;
        match found.targets.as_slice() {
            [target] => {
                c.cached_execute(VERIFY_HEADER, params![site, target.id, found.uncertain])?;
            }
            [a, b] if a != b => {
                let alternative = c
                    .cached_row(CHOICE, params![site, a.id, b.id], |r| {
                        r.get::<_, Option<i64>>(0)
                    })
                    .optional()?;
                match alternative {
                    Some(None) => {
                        c.cached_execute("INSERT INTO macro_headers VALUES(?1)", [site])?;
                    }
                    Some(Some(alias)) => {
                        let alias = super::visibility::visible(
                            c,
                            index,
                            row.get(1)?,
                            alias,
                            row.get(3)?,
                            Some(cancel),
                        )?;
                        if !alias.incomplete
                            && !alias.uncertain
                            && let [target] = alias.targets.as_slice()
                        {
                            c.cached_execute(VERIFY_HEADER, params![site, target.id, false])?;
                        }
                    }
                    None => {}
                }
            }
            _ => {}
        }
    }
    Ok(())
}

// A conditional direct include can still be mandatory inside the exact
// same branch or a descendant of it. Outer conditions are appended to
// the inner ones by the C syntax walker, always as entire conjuncts.
const VERIFY_HEADER: &str = r#"INSERT INTO macro_headers
 SELECT site.id FROM bindings_rows site CROSS JOIN symbols_rows s
 CROSS JOIN bindings_rows b ON b.file_id=s.file_id AND b.target_local=s.local_id
 WHERE site.id=?1 AND s.id=?2
 AND b.kind=(SELECT id FROM atoms WHERE value='native_macro_definition')
 AND b.imported_name=(SELECT id FROM atoms WHERE value='function-header')
 AND (NOT ?3 OR (
   site.type_name IS NOT NULL
   AND (b.type_name IS NULL OR EXISTS(SELECT 1 FROM cxx_guards g JOIN atoms a ON a.id=b.type_name
        WHERE g.file=b.file_id AND g.type_name=a.value))
   AND NOT EXISTS(SELECT 1 FROM bindings_rows u WHERE u.name_key=site.module_name
        AND u.kind=(SELECT id FROM atoms WHERE value='native_macro_undef'))
   AND EXISTS(SELECT 1 FROM cxx_include_conditions i JOIN facts_rows f
        ON f.file_id=i.file AND f.start_byte=i.site
        JOIN atoms outer_guard ON outer_guard.id=f.condition
        JOIN atoms site_guard ON site_guard.id=site.type_name
        WHERE (site.type_name=f.condition OR
              substr(site_guard.value,-length(outer_guard.value)-4)=' && '||outer_guard.value)
          AND i.file=site.file_id AND i.target=s.file_id AND i.site<site.start_byte
          AND i.inferred=0 AND i.scope=0 AND f.relation=(SELECT id FROM atoms WHERE value='includes'))
 ))"#;

// No inference from two unrelated definitions with similar text. Both
// targets must belong to one witnessed if/else in an unconditional header.
// A conditional undef or an ambiguous or inferred include ends the proof.
const CHOICE: &str = r#"SELECT pair.module_name
 FROM bindings_rows site CROSS JOIN symbols_rows a CROSS JOIN symbols_rows b
 CROSS JOIN bindings_rows pair ON pair.file_id=a.file_id AND pair.scope_id=0
 WHERE site.id=?1 AND a.id=?2 AND b.id=?3 AND a.file_id=b.file_id
 AND pair.kind=(SELECT id FROM atoms WHERE value='native_header_choice')
 AND pair.name_key=site.module_name
 AND pair.start_byte<=min(a.start_byte,b.start_byte) AND pair.end_byte>=max(a.end_byte,b.end_byte)
 AND (pair.type_name IS NULL OR EXISTS(SELECT 1 FROM cxx_guards g JOIN atoms t ON t.id=pair.type_name
      WHERE g.file=pair.file_id AND g.type_name=t.value))
 AND NOT EXISTS(SELECT 1 FROM bindings_rows u WHERE u.name_key=site.module_name
        AND u.kind=(SELECT id FROM atoms WHERE value='native_macro_undef'))
 AND (pair.file_id=site.file_id OR EXISTS(
      SELECT 1 FROM cxx_include_conditions i
      WHERE i.file=site.file_id AND i.target=pair.file_id AND i.site<site.start_byte
        AND i.inferred=0 AND i.conditional=0 AND i.scope=0))"#;
