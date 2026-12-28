// Purpose: 클래스 외부 메서드에서 비한정 필드의 타입을 따라 가시 멤버 후보를 찾는다.
// Pattern: Scoped Lookup.
// Usage: 일반 수신자 조회로 대상을 찾지 못한 C++ 호출에만 적용한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/qualified.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/visibility.rs.

use super::visibility::VISIBLE_FILES;
use crate::application::analysis::resolve::{FileContext, Lookup};
use crate::domain::diagnostics::Result;
use rusqlite::{OptionalExtension, params};
use std::sync::LazyLock;

// Both the field and the method must be reachable from this call. Looking
// up the spelling alone would mix unrelated headers with identical types.
static FIELD: LazyLock<String> = LazyLock::new(|| {
    format!(
        r#"{VISIBLE_FILES}
    SELECT CASE WHEN count(DISTINCT b.type_name)=1 AND (SELECT count(*) FROM visible)<=2048
        THEN min(t.value) END
    FROM symbols_rows s
    CROSS JOIN visible v ON v.file=s.file_id AND s.end_byte<=v.stop
    CROSS JOIN bindings_rows b ON b.file_id=s.file_id AND b.target_local=s.local_id
    CROSS JOIN atoms t ON t.id=b.type_name
    WHERE s.qualified_id=(SELECT id FROM atoms WHERE value=?3)
      AND s.kind_value=(SELECT id FROM atoms WHERE value='field')
      AND b.kind=(SELECT id FROM atoms WHERE value='field')"#
    )
});

static METHODS: LazyLock<String> = LazyLock::new(|| {
    format!(
        r#"{VISIBLE_FILES}
    INSERT OR IGNORE INTO resolution_candidates
    SELECT s.id FROM symbols_rows s
    CROSS JOIN visible v ON v.file=s.file_id AND s.end_byte<=v.stop
    WHERE s.qualified_id=(SELECT id FROM atoms WHERE value=?3)
      AND s.kind_value=(SELECT id FROM atoms WHERE value='method')
      AND s.language=(SELECT id FROM atoms WHERE value='cpp')"#
    )
});

impl Lookup<'_, '_> {
    pub(in crate::application::analysis::resolve) fn cpp_field_call(
        &mut self,
        file: &FileContext,
        position: usize,
        receiver: &str,
        member: &str,
    ) -> Result<bool> {
        if self.relation != "calls"
            || self.origin_file != file.id
            || self.receiver
            || receiver.contains(['.', ':'])
        {
            return Ok(false);
        }
        let c = self.connection;
        let Some(source)=c.cached_row(
            "SELECT q.value FROM symbols_rows s CROSS JOIN atoms q ON q.id=s.syntax_qualified_name
             WHERE s.id=?1 AND EXISTS (SELECT 1 FROM bindings_rows b WHERE b.file_id=s.file_id AND b.target_local=s.local_id
                 AND b.kind=(SELECT id FROM atoms WHERE value='owner_hint'))",
            [self.source],|r|r.get::<_,String>(0)
        ).optional()? else{return Ok(false)};
        let Some((owner, _)) = source.rsplit_once("::") else {
            return Ok(false);
        };
        let field = format!("{owner}::{receiver}");
        if !c.cached_row("SELECT EXISTS(SELECT 1 FROM symbols_rows WHERE qualified_id=(SELECT id FROM atoms WHERE value=?1)
                     AND kind_value=(SELECT id FROM atoms WHERE value='field'))",[&field],|r|r.get::<_,bool>(0))? {return Ok(false)}
        self.prepare_visibility(file.id, position)?;
        let Some(ty) = c.cached_row(&FIELD, params![file.id, position, field], |r| {
            r.get::<_, Option<String>>(0)
        })?
        else {
            return Ok(false);
        };
        // Template arguments and namespace macros can affect specialization.
        // Use the primary type only for suggestions, never for identity.
        let base = ty
            .split_once('<')
            .map_or(ty.as_str(), |(base, _)| base)
            .trim_ascii();
        if base.is_empty()
            || !base
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':'))
        {
            return Ok(false);
        }
        let mut namespace = if base.starts_with("::") {
            None
        } else {
            owner.rsplit_once("::").map(|(n, _)| n)
        };
        let ty = base.trim_start_matches("::");
        for _ in 0..32 {
            let method = match namespace {
                Some(ns) => format!("{ns}::{ty}::{member}"),
                None => format!("{ty}::{member}"),
            };
            if c.cached_execute(&METHODS, params![file.id, position, method])? > 0 {
                self.rule = "cpp_visible_field_type";
                self.candidate_only = true;
                self.reason =
                    Some("field type inferred from a visible out-of-line class declaration");
                return Ok(true);
            }
            let Some(ns) = namespace else { break };
            namespace = ns.rsplit_once("::").map(|(outer, _)| outer);
        }
        Ok(false)
    }
}
