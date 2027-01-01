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
        if explicit.is_some()
            && result.targets.is_empty()
            && !result.incomplete
            && self.prepared.native_macros
            && self.connection.cached_execute(
                "INSERT OR IGNORE INTO resolution_candidates
                 SELECT e.target FROM macro_expansions e JOIN symbols_rows s ON s.id=e.target
                 WHERE e.fact=?1 AND e.operand=0 AND s.name=(SELECT id FROM atoms WHERE value=?2)",
                rusqlite::params![self.fact, name],
            )? > 0
        {
            self.dependency("native_macro", name, true)?;
            self.candidate_only = true;
            self.rule = "native_macro_definition";
            self.reason = Some("macro supplied by the including source before this header");
            return Ok(Some(Disposition::Handled));
        }
        let found = !result.targets.is_empty();
        if explicit.is_some()
            && !found
            && !result.incomplete
            && self.prepared.native_macros
            && self.connection.cached_row(
                "SELECT EXISTS(SELECT 1 FROM macro_effects WHERE fact=?1)",
                [self.fact],
                |row| row.get::<_, bool>(0),
            )?
        {
            self.dependency("native_macro", name, false)?;
            self.external_target(&format!("macro:{name}"))?;
            self.rule = "native_header_contract";
            self.candidate_only = true;
            self.reason = Some(
                "the included library establishes the syntax role, but the macro definition is external",
            );
            return Ok(Some(Disposition::Handled));
        }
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
            // Different slices of one translation unit can use different
            // spellings of the same condition. Lexical dominance is stronger
            // than comparing reconstructed predicate strings.
            let proof = if uncertain
                && !result.incomplete
                && !result.may_be_undefined
                && let [target] = result.targets.as_slice()
            {
                self.connection.cached_row("SELECT direct FROM macro_aliases WHERE id=?1 AND file=?2 AND until_site>?3",
                    rusqlite::params![target.id,context.id,position],|r|r.get::<_,usize>(0)).optional()?
            } else {
                None
            };
            // Other references establish a link to the directive only.
            self.rule = "native_macro_definition";
            for target in result.targets {
                self.connection.cached_execute(
                    "INSERT OR IGNORE INTO resolution_candidates VALUES(?1)",
                    [target.id],
                )?;
            }
            if let Some(direct) = proof {
                if direct <= position {
                    self.rule = "guarded_macro_alias";
                    self.reason = Some("unique local macro alias from a guarded declaration");
                }
            } else if uncertain {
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

// An alias names an object in the preprocessing namespace, independently
// of C statement recovery. Index only digest-verified, never-removed
// aliases. A local guard supports an inference outside the protected region.
pub(super) fn prepare_aliases(c: &crate::infrastructure::index::cached::Sql<'_>) -> Result<()> {
    c.cached_execute("DELETE FROM macro_aliases", [])?;
    c.cached_execute("WITH resets(file,key) AS MATERIALIZED (
          SELECT file_id,name_key FROM bindings_rows WHERE kind=(SELECT id FROM atoms WHERE value='native_macro_undef'))
        INSERT OR IGNORE INTO macro_aliases
        SELECT s.id,s.file_id,1,CAST(d.value AS INTEGER),CAST(u.value AS INTEGER)
        FROM bindings_rows b JOIN symbols_rows s ON s.file_id=b.file_id AND s.local_id=b.target_local
        JOIN atoms d ON d.id=b.module_name JOIN atoms u ON u.id=b.imported_name
        WHERE b.kind=(SELECT id FROM atoms WHERE value='native_alias_region')
          AND NOT EXISTS (SELECT 1 FROM resets x WHERE x.file=b.file_id AND x.key=(SELECT id FROM atoms WHERE value='@native-macro:'||(SELECT value FROM atoms WHERE id=s.name)))",[])?;
    if !c.cached_row("SELECT EXISTS(SELECT 1 FROM diagnostics WHERE code IN ('source_syntax_partial','source_macro_incomplete'))",[],|r|r.get::<_,bool>(0))? {
        return Ok(())
    }
    c.execute_batch(
        "WITH guards(file,condition,first) AS MATERIALIZED (
            SELECT s.file_id, a.id,min(s.start_byte) FROM symbols_rows s
            JOIN atoms n ON n.id=s.name JOIN atoms a ON a.id=s.condition
            WHERE s.kind_value=(SELECT id FROM atoms WHERE value='macro')
              AND a.value='(!defined('||n.value||'))'
            GROUP BY s.file_id,a.id
         )
         INSERT OR IGNORE INTO macro_aliases
         SELECT s.id,s.file_id,s.condition IS NOT NULL,NULL,NULL
         FROM bindings_rows b JOIN symbols_rows s
            ON s.file_id=b.file_id AND s.local_id=b.target_local
         LEFT JOIN guards g ON g.file=s.file_id AND g.condition=s.condition
         WHERE b.kind=(SELECT id FROM atoms WHERE value='native_macro_object')
           AND b.module_name IS NOT NULL AND (s.condition IS NULL OR g.first<s.start_byte)
           AND b.name_key NOT IN (SELECT name_key FROM bindings_rows WHERE kind=
                (SELECT id FROM atoms WHERE value='native_macro_undef') AND name_key IS NOT NULL);",
    )?;
    Ok(())
}
