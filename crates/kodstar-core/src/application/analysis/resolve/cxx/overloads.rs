// Purpose: 가시 범위 안에서 기본형 인자와 수신자 한정자가 일치하는 유일한 오버로드를 선택한다.
// Pattern: Conservative Refinement.
// Usage: 일반 이름 조회가 둘 이상의 후보를 찾은 뒤, 관계를 공개하기 전에 실행한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/arguments.rs, crates/kodstar-core/src/application/analysis/resolve/facts.rs.

use crate::application::analysis::resolve::Lookup;
use crate::domain::{diagnostics::Result, languages::Language};
use rusqlite::{OptionalExtension, params};

impl Lookup<'_, '_> {
    pub(in crate::application::analysis::resolve) fn literal_overload(
        &mut self,
        scope: u32,
        position: usize,
    ) -> Result<()> {
        if self.language != Language::Cpp
            || self.relation != "calls"
            || !matches!(
                self.rule,
                "lexical_binding" | "explicit_owner_or_receiver_type"
            )
            || self.candidate_only
            || self.has_externals()
            || !self.prepared.cpp_literals
        {
            return Ok(());
        }
        let c = self.connection;
        if !c.cached_row(
            "SELECT EXISTS(SELECT 1 FROM resolution_candidates LIMIT 1 OFFSET 1)",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(());
        }
        let Some((mut args,mode)) = c
            .cached_row(
                "SELECT a.value,(SELECT value FROM atoms WHERE id=b.imported_name) FROM bindings_rows b CROSS JOIN atoms a ON a.id=b.module_name
             WHERE b.file_id=?1 AND b.scope_id=?2 AND b.start_byte=?3
               AND b.name_key=(SELECT id FROM atoms WHERE value='@cpp-literals')
               AND b.kind=(SELECT id FROM atoms WHERE value='cpp_literal_arguments')",
                params![self.origin_file, scope, position],
                |r| Ok((r.get::<_, String>(0)?,r.get::<_,Option<String>>(1)?)),
            )
            .optional()?
        else {
            return Ok(());
        };
        let mut inferred = mode.is_some();
        let member = matches!(mode.as_deref(), Some("mutable" | "const"));
        if member != (self.rule == "explicit_owner_or_receiver_type") {
            return Ok(());
        }
        if let Some(kind @ ("alias" | "macro")) = mode.as_deref() {
            let Some(ty) = self.header_argument(kind, &args, position)? else {
                return Ok(());
            };
            args = format!("({ty},)");
        }
        if member {
            super::super::identities::candidates(c)?;
        }
        let mut query = c.cached_prepare(
            "SELECT s.id,s.owner_id,a.value,
              (s.file_id<>?1 OR s.start_byte<?2)
                AND (s.condition IS NULL OR EXISTS(SELECT 1 FROM cxx_guards g
                     WHERE g.file=s.file_id AND g.type_name=(SELECT value FROM atoms WHERE id=s.condition)))
                AND s.kind_value=(SELECT id FROM atoms WHERE value=?3)
                AND NOT EXISTS(SELECT 1 FROM atoms WHERE id=s.signature AND instr(value,'...')>0),
              expanded.value
             FROM resolution_candidates c CROSS JOIN symbols_rows s ON s.id=c.id
             LEFT JOIN bindings_rows b ON b.file_id=s.file_id AND b.target_local=s.local_id
                 AND b.kind=(SELECT id FROM atoms WHERE value='cxx_callable')
             LEFT JOIN atoms a ON a.id=b.module_name
             LEFT JOIN bindings_rows extra ON extra.file_id=s.file_id AND extra.target_local=s.local_id
                AND extra.kind=(SELECT id FROM atoms WHERE value='cpp_parameter_types')
             LEFT JOIN atoms expanded ON expanded.id=extra.module_name",
        )?;
        let mut rows = query.query(params![
            self.origin_file,
            position,
            if member { "method" } else { "function" }
        ])?;
        let arity = memchr::memchr_iter(b',', args.as_bytes()).count();
        let mut owner = None;
        let mut target = None;
        let mut best = u8::MAX;
        let mut tied = false;
        while let Some(r) = rows.next()? {
            if !r.get::<_, bool>(3)? {
                return Ok(());
            }
            let Some(id) = r.get::<_, Option<i64>>(1)? else {
                return Ok(());
            };
            if owner.replace(id).is_some_and(|prior| prior != id) {
                return Ok(());
            }
            let Some(signature) = r
                .get_ref(2)?
                .as_str_or_null()
                .map_err(rusqlite::Error::from)?
            else {
                return Ok(());
            };
            // A missing, templated, reference, pointer or qualified overload
            // prevents a proof. Never rank conversions by textual similarity.
            let Some((parameters, _)) = signature.split_once("->") else {
                return Ok(());
            };
            let normalized = r
                .get_ref(4)?
                .as_str_or_null()
                .map_err(rusqlite::Error::from)?;
            inferred |= normalized.is_some();
            let parameters = normalized.unwrap_or(parameters);
            let (parameters, cv) = if member && let Some(base) = parameters.strip_suffix("const") {
                (base, u8::from(mode.as_deref() != Some("const")))
            } else if member && mode.as_deref() == Some("const") {
                continue;
            } else {
                (parameters, 0)
            };
            let Some(types) = parameters
                .strip_prefix('(')
                .and_then(|p| p.strip_suffix(",)"))
            else {
                return Ok(());
            };
            // A longer declaration may accept the same arguments via defaults.
            // The canonical signature deliberately omits those expressions.
            if types.split(',').count() != arity {
                return Ok(());
            }
            if !types
                .split(',')
                .all(|p| matches!(p, "int" | "float" | "double" | "char" | "bool" | "short"))
            {
                return Ok(());
            }
            // A signed short promotes to int. Avoid ranking unrelated conversions
            // and mixed receiver/parameter preferences.
            let rank = if parameters == args {
                cv
            } else if !member && args == "(short,)" && parameters == "(int,)" {
                1
            } else {
                continue;
            };
            if rank < best {
                best = rank;
                tied = false;
                target = Some(r.get::<_, i64>(0)?);
            } else if rank == best {
                tied = true;
            }
        }
        drop(rows);
        if let Some(id) = target.filter(|_| !tied) {
            c.cached_execute("DELETE FROM resolution_candidates WHERE id<>?1", [id])?;
            self.rule = if inferred {
                "cpp_argument_overload"
            } else {
                "cpp_literal_overload"
            };
        }
        Ok(())
    }
    fn header_argument(&self, kind: &str, name: &str, position: usize) -> Result<Option<String>> {
        let query = if kind == "alias" { ALIAS } else { MACRO };
        Ok(self
            .connection
            .cached_row(query, params![self.origin_file, position, name], |r| {
                r.get(0)
            })?)
    }
}

// An alias is usable only through one preceding, unconditional quoted
// include. Local declarations and competing providers veto the match.
const ALIAS: &str = r#"SELECT CASE WHEN count(*)=1 AND max(i.inferred OR i.conditional)=0
        AND max(b.type_name IS NOT NULL AND g.type_name IS NOT (SELECT value FROM atoms WHERE id=b.type_name))=0
        THEN min(a.value) END
    FROM cxx_include_conditions i
    CROSS JOIN bindings_rows b ON b.file_id=i.target AND b.scope_id=0
        AND b.name_key=(SELECT id FROM atoms WHERE value='@cpp-alias:'||?3)
    LEFT JOIN atoms a ON a.id=b.module_name
    LEFT JOIN cxx_guards g ON g.file=b.file_id
    WHERE i.file=?1 AND i.site<?2 AND i.scope=0
    AND NOT EXISTS(SELECT 1 FROM bindings_rows local WHERE local.file_id=?1
       AND local.name_key=b.name_key AND local.start_byte<?2)"#;

// Only a numeric replacement immediately visible from every direct consumer
// can type a header argument. An intervening include could redefine it.
const MACRO: &str = r#"WITH consumers AS (
    SELECT i.file,i.site, i.inferred OR i.conditional OR i.scope<>0 AS uncertain,
        (SELECT CASE WHEN b.type_name IS NULL AND b.kind=(SELECT id FROM atoms WHERE value='native_macro_object')
          AND NOT EXISTS (SELECT 1 FROM cxx_include_conditions j WHERE j.file=i.file AND j.site BETWEEN b.end_byte AND i.site-1)
          THEN a.value END
        FROM bindings_rows b LEFT JOIN atoms a ON a.id=b.imported_name
        WHERE b.file_id=i.file AND b.scope_id=0 AND b.start_byte<i.site
          AND b.name_key=(SELECT id FROM atoms WHERE value='@native-macro:'||?3)
        ORDER BY b.start_byte DESC LIMIT 1) AS ty
    FROM cxx_include_conditions i WHERE i.target=?1)
    SELECT CASE WHEN max(uncertain)=0 AND count(*)=count(ty) AND min(ty)=max(ty)
       AND min(ty) IN ('int','float','double')
       AND NOT EXISTS(SELECT 1 FROM bindings_rows b WHERE b.file_id=?1 AND b.start_byte<?2
           AND b.name_key IN (SELECT id FROM atoms WHERE value IN ('@native-macro:'||?3,?3,'*')))
       THEN min(ty) END FROM consumers"#;
