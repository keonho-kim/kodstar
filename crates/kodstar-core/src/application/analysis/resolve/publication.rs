// Purpose: 해석 증거·관계를 디스크 작업 집합에 기록하고 같은 세대에 공개.
// Pattern: Simple Module.
// Usage: resolve가 fact별 결과를 쓰고 읽기 cursor 종료 후 flush.
// Related: crates/kodstar-core/src/application/analysis/resolve/mod.rs, crates/kodstar-core/src/infrastructure/index/schema.rs.

use crate::application::analysis::resolve::{FileContext, Lookup, identities};
use crate::domain::diagnostics::{Error, Result};
use crate::infrastructure::index::cached::Sql as Connection;
use crate::infrastructure::index::dependencies::journal::Journal;
use rusqlite::params;

pub(super) fn flush(c: &Connection, full: bool, journal: Journal<'_>) -> Result<()> {
    {
        let _span = tracing::info_span!("publish_dependencies").entered();
        journal.publish()?;
    }

    flush_relationships(c, full)?;

    crate::infrastructure::index::dictionary::retirement::run(c)?;
    crate::infrastructure::index::dictionary::routing::collect(c)?;

    c.execute_batch("DELETE FROM relation_prior;")?;
    Ok(())
}

pub(super) fn flush_relationships(c: &Connection, full: bool) -> Result<()> {
    let pending: bool = c.cached_row(
        "SELECT EXISTS(SELECT 1 FROM resolution_relationships) OR EXISTS(SELECT 1 FROM relation_prior)",
        [],
        |r| r.get(0),
    )?;
    if !pending {
        return Ok(());
    }
    let _span = tracing::info_span!("publish_relationships").entered();
    identities::publication(c)?;
    crate::infrastructure::index::relations::publish(c, full)?;
    c.cached_execute("DELETE FROM resolution_relationships", [])?;
    Ok(())
}

impl Lookup<'_, '_> {
    pub(super) fn publish(
        &mut self,
        context: &FileContext,
        scope: u32,
        source: i64,
        expression: &str,
        merged: bool,
        output: &super::prepared::Publications<'_>,
    ) -> Result<()> {
        if self.external_scope_id != 0 {
            return Err(Error::operation(
                "cannot publish an unfinished external lookup scope",
            ));
        }
        let fact = self
            .fact
            .ok_or_else(|| Error::operation("cannot publish lookup without a syntax fact"))?;
        let mut source = self.source_override.unwrap_or(source);
        if merged {
            identities::candidates(self.connection)?;
            source = self.connection.cached_row(
                "SELECT COALESCE(g.canonical_id,s.id) FROM symbols s LEFT JOIN symbol_aliases g ON g.symbol_id=s.id WHERE s.id=?1",
                [source],
                |r| r.get(0),
            )?;
        }
        let (count, external_count) = self.prepared.counts()?;
        if count > 0 {
            self.native_macro_candidates(context)?;
        }
        self.recovered_source_candidates(context)?;
        self.dependency(
            "expression",
            &format!(
                "{}:{}:{scope}:{expression}",
                context.language.as_str(),
                context.module
            ),
            count > 0,
        )?;
        let ambiguous = count + external_count > 1;
        if count > 0 {
            let state = if ambiguous {
                "ambiguous"
            } else if self.candidate_only {
                "candidate"
            } else {
                "resolved"
            };
            let reason = if ambiguous {
                Some("multiple internal or external matching definitions")
            } else if self.candidate_only {
                self.reason
            } else {
                None
            };
            output
                .internal
                .execute(params![fact, source, state, self.rule, reason])?;
        }
        if external_count > 0 {
            let state = if ambiguous {
                "ambiguous"
            } else if self.candidate_only {
                "candidate"
            } else if matches!(self.relation, "imports" | "reexports")
                || matches!(self.rule, "language_builtin" | "manifest_dependency")
            {
                "resolved"
            } else {
                "candidate"
            };
            let reason = if ambiguous {
                "multiple internal or external matching definitions"
            } else {
                self.reason.unwrap_or("external target is not indexed")
            };
            output
                .external
                .execute(params![fact, source, state, self.rule, reason])?;
        } else if count == 0 {
            output.unresolved.execute(params![
                fact,
                source,
                self.rule,
                self.reason
                    .unwrap_or("no matching binding or explicit module definition")
            ])?;
        }
        Ok(())
    }
}
