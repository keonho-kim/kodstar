// Purpose: 미확장 native 매크로 문맥에서 해석 결과의 증명 수준과 진단을 제한.
// Pattern: Resolution Policy.
// Usage: 해석 시작과 관계 공개가 저장된 구문 경계 표식을 소비.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/macros.rs, crates/kodstar-core/src/application/analysis/resolve/publication.rs.

use crate::application::analysis::resolve::{FileContext, Lookup};
use crate::domain::diagnostics::Result;
use crate::domain::languages::Language;
use crate::infrastructure::index::cached::Sql as Connection;
use rusqlite::params;

pub(in crate::application::analysis::resolve) mod directives;
mod forward;
mod headers;
mod lookup;
mod members;
pub(in crate::application::analysis::resolve) mod memo;
mod requirements;
pub(super) mod sites;
mod visibility;

pub(super) enum Active {
    Missing,
    Unique(i64),
    Indeterminate,
}

// A single possible definition can support a candidate even under a
// preprocessing condition. A truncated search can never prove uniqueness.
pub(super) fn active(
    c: &Connection,
    index: Option<&directives::Index>,
    file: i64,
    key: i64,
    site: usize,
    cancel: &crate::Cancellation,
) -> Result<Active> {
    let found = visibility::visible(c, index, file, key, site, Some(cancel))?;
    Ok(match found.targets.as_slice() {
        _ if found.incomplete => Active::Indeterminate,
        [] => Active::Missing,
        [target] => Active::Unique(target.id),
        _ => Active::Indeterminate,
    })
}

pub(in crate::application::analysis::resolve) fn diagnostics(
    connection: &Connection,
    present: bool,
    index: Option<&directives::Index>,
    cancel: &crate::Cancellation,
) -> Result<()> {
    connection.cached_execute(
        "DELETE FROM diagnostics WHERE code='unexpanded_native_macros'",
        [],
    )?;
    if present {
        headers::verify(connection, index, cancel)?;
        connection.cached_execute("INSERT INTO diagnostics(file_id,code,message)
            SELECT DISTINCT file_id,'unexpanded_native_macros','Unexpanded macro bodies may change binding and ownership'
            FROM bindings_rows b WHERE kind=(SELECT id FROM atoms WHERE value='native_macro_context')
             AND b.id NOT IN (SELECT binding FROM macro_headers)", [])?;
    }
    requirements::validate(connection, index, cancel)
}

impl Lookup<'_, '_> {
    fn macro_argument(&self) -> Result<bool> {
        if let (Some(index), Some(site)) = (&self.prepared.directives, self.position)
            && !index.possible_argument(self.origin_file, site)
        {
            return Ok(false);
        }
        let mut q = self.connection.cached_prepare(
            "SELECT m.name,m.site,m.external FROM facts_rows u
             CROSS JOIN macro_sites m ON m.file=u.file_id AND m.scope=u.scope_id
             WHERE u.id=?1 AND m.site<u.start_byte AND m.last>=u.end_byte LIMIT 17",
        )?;
        let mut rows = q.query([self.fact])?;
        let mut count = 0;
        while let Some(row) = rows.next()? {
            count += 1;
            if count > 16 || row.get::<_, bool>(2)? {
                return Ok(true);
            }
            let state = self.macro_at(row.get(0)?, row.get(1)?)?;
            if state.incomplete || !state.targets.is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(in crate::application::analysis::resolve) fn native_macro_candidates(
        &mut self,
        context: &FileContext,
    ) -> Result<()> {
        if matches!(self.rule, "native_macro_definition")
            || self.candidate_only
            || !matches!(context.language, Language::C | Language::Cpp)
        {
            return Ok(());
        }
        if self.relation == "calls" && self.macro_argument()? {
            self.candidate_only = true;
            self.reason = Some("macro expansion can discard, repeat or stringify this argument");
            return Ok(());
        }
        if !self.prepared.native_macros {
            return Ok(());
        }
        let uncertain: bool =
            self.connection
                .cached_row(AFFECTED, params![self.fact, context.id], |row| row.get(0))?;
        if uncertain {
            // A preceding macro can wrap the owner's namespace. It cannot
            // change the relative binding of two members already inside the
            // same explicit body, unless it also affects that body.
            if self.rule == "lexical_binding"
                && self.relation == "calls"
                && self.same_member_scope()?
            {
                return Ok(());
            }
            self.candidate_only = true;
            self.reason = Some("unexpanded native macros may change binding or ownership");
        }
        Ok(())
    }
}

const AFFECTED: &str = r#"SELECT EXISTS(
    SELECT 1 FROM facts_rows u CROSS JOIN bindings_rows b ON b.file_id=?2 AND b.scope_id=0
    WHERE u.id=?1 AND b.name_key=(SELECT id FROM atoms WHERE value='<native-macro-context>')
      AND b.kind=(SELECT id FROM atoms WHERE value='native_macro_context')
      AND u.start_byte>=b.start_byte AND u.start_byte<b.end_byte
      AND b.id NOT IN (SELECT binding FROM macro_headers))
 OR EXISTS(
    SELECT 1 FROM resolution_candidates c CROSS JOIN symbols_rows t ON t.id=c.id
    CROSS JOIN bindings_rows b ON b.file_id=t.file_id AND b.scope_id=0
    WHERE b.name_key=(SELECT id FROM atoms WHERE value='<native-macro-context>')
      AND b.kind=(SELECT id FROM atoms WHERE value='native_macro_context')
      AND t.start_byte>=b.start_byte AND t.start_byte<b.end_byte
      AND b.id NOT IN (SELECT binding FROM macro_headers))"#;
