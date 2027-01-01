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
mod expansion;
mod forward;
mod headers;
mod lookup;
mod members;
pub(in crate::application::analysis::resolve) mod memo;
mod proofs;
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
    selected: &crate::application::workspace::SelectedProject,
    cancel: &crate::Cancellation,
) -> Result<()> {
    connection.cached_execute(
        "DELETE FROM diagnostics WHERE code IN ('unexpanded_native_macros','native_macro_model')",
        [],
    )?;
    connection.cached_execute("DELETE FROM macro_effects", [])?;
    if present {
        lookup::prepare_aliases(connection)?;
        headers::verify(connection, index, cancel)?;
        expansion::resolve(connection, index, selected, cancel)?;
        proofs::intervals(connection, cancel)?;
        connection.cached_execute(
            "INSERT INTO diagnostics(file_id,code,message,line)
             SELECT f.file_id,'native_macro_model',
                printf('%d macro site(s) with a static effect derived from visible headers or definitions. Check macro_effect for the operands and resolution for target certainty.',count(*)),min(f.line)
             FROM macro_effects m CROSS JOIN facts_rows f ON f.id=m.fact GROUP BY f.file_id",[])?;
        connection.cached_execute(
            "WITH pending AS (
                SELECT b.file_id,b.spelling,b.site, count(*) OVER(PARTITION BY b.file_id) AS sites,
                  row_number() OVER(PARTITION BY b.file_id ORDER BY b.site,b.id) AS ordinal
                FROM native_contexts b WHERE b.id NOT IN (SELECT binding FROM macro_headers))
             INSERT INTO diagnostics(file_id,code,message,line)
             SELECT p.file_id,'unexpanded_native_macros',
               printf('%d unexpanded macro site(s) may change binding or ownership. First macro %s',
                    p.sites,substr(a.value,15,128)),
               (SELECT min(f.line) FROM facts_rows f WHERE f.file_id=p.file_id
                    AND f.expression=p.spelling AND f.start_byte=p.site)
             FROM pending p LEFT JOIN atoms a ON a.id=p.spelling WHERE p.ordinal=1",
            [],
        )?;
    }
    requirements::validate(connection, index, selected, cancel)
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
        if matches!(self.rule, "native_macro_definition" | "guarded_macro_alias")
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

// Intervals are disjoint half-open ranges. Only the immediately preceding
// start can contain the point, even in a file with thousands of macros.
const AFFECTED: &str = r#"SELECT EXISTS(
    SELECT 1 FROM facts_rows u WHERE u.id=?1 AND u.start_byte<(
        SELECT last FROM macro_intervals WHERE file=?2 AND first<=u.start_byte ORDER BY first DESC LIMIT 1))
 OR EXISTS(
    SELECT 1 FROM resolution_candidates c CROSS JOIN symbols_rows t ON t.id=c.id
    WHERE t.start_byte<(
        SELECT last FROM macro_intervals WHERE file=t.file_id AND first<=t.start_byte ORDER BY first DESC LIMIT 1))"#;
