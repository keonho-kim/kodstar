// Purpose: 사용 위치의 매크로 가시성을 호출·참조 후보와 증거로 변환한다.
// Pattern: Ordered Lookup.
// Usage: inputs가 호출·초기화 식별자·구조적 매크로를 전달한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/macros.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/mod.rs.

use super::visibility::Visible;
use crate::application::analysis::resolve::{FileContext, Lookup, inputs::Disposition};
use crate::domain::diagnostics::Result;
use rusqlite::OptionalExtension;

impl Lookup<'_, '_> {
    pub(in crate::application::analysis::resolve) fn native_macro_input(
        &mut self,
        context: &FileContext,
        expression: &str,
        position: usize,
    ) -> Result<Option<Disposition>> {
        let explicit = expression.strip_prefix("@native-macro:");
        let name = explicit.unwrap_or(expression);
        let initializer = explicit.is_none() && self.relation == "references";
        if explicit.is_none()
            && (!initializer && self.relation != "calls"
                || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        {
            return Ok(None);
        }
        // Ordinary calls without a macro name should not enumerate any headers.
        let key = match (
            explicit,
            self.expression_atom,
            self.prepared.directives.as_deref(),
        ) {
            (Some(_), Some(atom), _) => Some(atom),
            (None, Some(atom), Some(index)) => index.key(atom),
            _ => self
                .connection
                .cached_row(
                    "SELECT id FROM atoms WHERE value='@native-macro:'||?1",
                    [name],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?,
        };
        let mut result = match key {
            Some(key) => self.macro_at(key, position)?,
            None => Visible::default(),
        };
        if initializer {
            // A function-like definition is inert without an argument list.
            // Preserve both hits and misses so include changes can invalidate them.
            let count = result.targets.len();
            result.targets.retain(|t| t.object_like);
            result.uncertain |= result.targets.len() != count;
            if result.targets.is_empty() && !result.incomplete {
                self.dependency("native_macro", name, false)?;
                return Ok(Some(Disposition::Discarded));
            }
        }
        let found = !result.targets.is_empty();
        if result.incomplete {
            self.candidate_only = true;
            self.reason = Some("macro visibility exceeds the include traversal limit");
        }
        if !found && !initializer && explicit.is_none() {
            if super::sites::external(
                self.connection,
                self.prepared.directives.as_deref(),
                context.id,
                position,
            )? {
                self.dependency("native_macro", name, false)?;
                self.external_target(&format!("macro:{name}"))?;
                self.rule = "native_external_macro";
                self.candidate_only = true;
                self.reason = Some(
                    "pointer type argument and matching system header, definition not indexed",
                );
                return Ok(Some(Disposition::Handled));
            }
            // A missing function-like macro cannot become an unrelated
            // function by spelling alone. Keep the miss for header edits.
            if !self.prepared.quality.may_be_partial(context.id)
                || !self.connection.cached_row(
                    "SELECT EXISTS(SELECT 1 FROM bindings_rows b
                WHERE file_id=?1 AND scope_id=0 AND start_byte=?2
                  AND name_key=(SELECT id FROM atoms WHERE value='@native-macro:'||?3)
                  AND kind IN (SELECT id FROM atoms WHERE value IN ('native_type_requirement','native_pointer_requirement')))",
                    rusqlite::params![context.id, position, name],
                    |r| r.get::<_, bool>(0),
                )?
            {
                return Ok(None);
            }
        }
        self.dependency("native_macro", name, found)?;
        if found {
            let uncertain = result.uncertain || self.connection.cached_row(
                "SELECT EXISTS(SELECT 1 FROM facts_rows u WHERE u.id=?1 AND u.condition IS NOT NULL
                 AND NOT EXISTS(SELECT 1 FROM cxx_guards g JOIN atoms a ON a.id=u.condition
                     WHERE g.file=u.file_id AND g.type_name=a.value))",
                [self.fact], |r|r.get::<_,bool>(0),
            )?;
            if !initializer
                && explicit.is_none()
                && !result.uncertain
                && !result.incomplete
                && let [target] = result.targets.as_slice()
                && self.forward_macro(context, position, target.id, uncertain)?
            {
                return Ok(Some(Disposition::Handled));
            }
            // Other references establish a link to the directive only.
            self.rule = "native_macro_definition";
            for target in result.targets {
                self.connection.cached_execute(
                    "INSERT OR IGNORE INTO resolution_candidates VALUES(?1)",
                    [target.id],
                )?;
            }
            if uncertain {
                self.candidate_only = true;
                self.reason =
                    Some("macro definition depends on preprocessing or include selection");
            }
        } else {
            self.rule = "native_macro_syntax";
            if !result.incomplete {
                self.reason = Some(if explicit.is_some() {
                    "native macro expansion is not evaluated"
                } else {
                    "argument syntax requires a visible function-like macro"
                });
            }
        }
        Ok(Some(Disposition::Handled))
    }
}
