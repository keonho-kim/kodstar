// Purpose: 매크로가 감싼 명시적 소유자에서 같은 멤버 간 호출의 근거를 검증한다.
// Pattern: Bounded evidence lookup.
// Usage: 단일 어휘 바인딩에 한해 호출 위치와 겹치는 매크로를 검사한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/macros/mod.rs, crates/kodstar-core/src/infrastructure/parse/cxx/macros/annotations.rs.

use super::Lookup;
use crate::domain::diagnostics::Result;

impl Lookup<'_, '_> {
    pub(super) fn same_member_scope(&self) -> Result<bool> {
        // Use the writer's proof from the same visibility interval, including
        // on snapshot readers. No second header traversal at every call site.
        self.connection
            .cached_row(LOCAL, [self.fact], |r| r.get(0))
            .map_err(Into::into)
    }
}

// Outer namespace wrappers cannot separate two members of the same
// explicit class. An opaque declaration touching either one still can.
const LOCAL: &str = r#"SELECT count(*)>0 AND count(b.id)=count(h.binding) FROM facts_rows u
    CROSS JOIN symbols_rows s ON s.id=u.source_id
    CROSS JOIN symbols_rows owner ON owner.id=s.owner_id
    CROSS JOIN resolution_candidates c CROSS JOIN symbols_rows t ON t.id=c.id
    LEFT JOIN bindings_rows b ON b.file_id=u.file_id AND b.scope_id=0
      AND b.name_key=(SELECT id FROM atoms WHERE value='<native-macro-context>')
      AND b.kind=(SELECT id FROM atoms WHERE value='native_macro_context')
      AND ((b.start_byte>=owner.start_byte AND b.start_byte<=u.start_byte AND
            (b.end_byte>u.start_byte OR (b.start_byte<=t.start_byte AND b.end_byte>t.start_byte)))
        OR (b.imported_name IS NULL AND b.start_byte<owner.start_byte AND b.end_byte>owner.start_byte))
    LEFT JOIN macro_headers h ON b.id=h.binding AND b.imported_name IN
        (SELECT id FROM atoms WHERE value IN ('member-specifier','unnamed-constraint'))
    WHERE u.id=?1 AND u.expression=t.name AND t.owner_id=owner.id
      AND owner.kind_value IN (SELECT id FROM atoms WHERE value IN ('class','struct','module'))
      AND t.kind_value IN (SELECT id FROM atoms WHERE value IN ('function','method'))
      AND owner.file_id=u.file_id AND t.file_id=u.file_id
      AND owner.start_byte<=min(s.start_byte,t.start_byte) AND t.start_byte<u.start_byte
      AND owner.end_byte>=max(s.end_byte,t.end_byte)
      AND NOT EXISTS(SELECT 1 FROM resolution_candidates LIMIT 1 OFFSET 1)
      AND (u.condition IS NULL OR EXISTS(SELECT 1 FROM cxx_guards g JOIN atoms a ON a.id=u.condition
                 WHERE g.file=u.file_id AND g.type_name=a.value))
      AND (t.condition IS NULL OR EXISTS(SELECT 1 FROM cxx_guards g JOIN atoms a ON a.id=t.condition
                 WHERE g.file=t.file_id AND g.type_name=a.value))
    "#;
