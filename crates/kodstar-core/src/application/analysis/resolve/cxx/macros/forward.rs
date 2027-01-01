// Purpose: 이름과 인자 순서를 보존하는 매크로의 함수 후보를 호출 지점에서 찾는다.
// Pattern: Evidence Refinement.
// Usage: include·해제·조건을 확인한 단일 매크로에만 적용한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/macros/forward.rs, crates/kodstar-core/src/application/analysis/resolve/publication.rs.

use super::{FileContext, Lookup};
use crate::domain::diagnostics::Result;
use rusqlite::{OptionalExtension, params};

impl Lookup<'_, '_> {
    pub(super) fn forward_macro(
        &mut self,
        context: &FileContext,
        position: usize,
        definition: i64,
        conditional: bool,
    ) -> Result<bool> {
        let c = self.connection;
        let Some((name, scope, another, arity)) = c
            .cached_row(FORWARD, params![definition, self.fact], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, u32>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })
            .optional()?
        else {
            return Ok(false);
        };
        if let Some(key) = another {
            let nested = self.macro_at(key, position)?;
            if nested.incomplete || nested.uncertain {
                return Ok(false);
            }
            // A parenthesized self-forwarder terminates the expansion. Only
            // follow a second directive if it is that exact terminal form.
            if let [other] = nested.targets.as_slice() {
                if other.id != definition
                    && !c.cached_row(
                        "SELECT EXISTS(SELECT 1 FROM symbols_rows s
                     JOIN bindings_rows b ON b.file_id=s.file_id AND b.target_local=s.local_id
                     JOIN atoms a ON a.id=b.module_name WHERE s.id=?1 AND a.value=?2||':'||?3)",
                        params![
                            other.id,
                            blake3::hash(name.as_bytes()).to_hex().as_str(),
                            arity
                        ],
                        |r| r.get::<_, bool>(0),
                    )?
                {
                    return Ok(false);
                }
            } else if !nested.targets.is_empty() {
                return Ok(false);
            }
        }
        // Reuse the real call's lexical scope. Never follow replacement
        // chains or pick an overload by textual similarity.
        self.bare(context, scope, position, &name, 0)?;
        c.cached_execute(
            "DELETE FROM resolution_candidates WHERE id NOT IN
            (SELECT id FROM symbols_rows WHERE id=resolution_candidates.id AND
            kind_value IN (SELECT id FROM atoms WHERE value IN ('function','method'))
            AND (file_id<>?1 OR start_byte<?2))",
            params![context.id, position],
        )?;
        if !self.has_candidates()? || self.has_externals() {
            self.prepared.clear()?;
            self.external_present = false;
            self.pending_external.clear();
            self.reason = None;
            self.candidate_only = false;
            return Ok(false);
        }
        self.forwarded_from = Some((definition, conditional));
        self.rule = "native_macro_forward";
        self.candidate_only |= conditional;
        self.reason = Some(
            "direct macro forwarding preserves the argument list; runtime dispatch is unverified",
        );
        Ok(true)
    }
}

// An alias accepts any argument list. For a function-like macro, require
// the exact number of arguments established by the call-site parser.
const FORWARD: &str = r#"SELECT n.name,u.scope_id,
    (SELECT id FROM atoms WHERE value='@native-macro:'||n.name),arity.value
    FROM symbols_rows s
    CROSS JOIN bindings_rows b ON b.file_id=s.file_id AND b.target_local=s.local_id
    CROSS JOIN atoms a ON a.id=b.module_name
    CROSS JOIN macro_callees n ON n.hash=substr(a.value,1,64)
    CROSS JOIN facts_rows u ON u.id=?2
    CROSS JOIN macro_sites call ON call.file=u.file_id AND call.scope=u.scope_id
         AND call.site=u.start_byte AND call.name=b.name_key
    LEFT JOIN atoms arity ON arity.id=call.arity
    WHERE s.id=?1 AND n.name IS NOT NULL AND substr(a.value,66) IN ('*',arity.value)
      AND b.kind IN (SELECT id FROM atoms WHERE value IN ('native_macro_definition','native_macro_object'))"#;
