// Purpose: 해석 근거와 관계 판정을 공유해 메모리 또는 SQL에 준비하고 같은 세대에 공개.
// Pattern: Simple Module.
// Usage: resolve가 fact별 결과를 쓰고 읽기 cursor 종료 후 flush.
// Related: crates/kodstar-core/src/application/analysis/resolve/mod.rs, crates/kodstar-core/src/infrastructure/index/relations/bulk.rs.

use crate::application::analysis::resolve::{FileContext, Lookup, identities};
use crate::domain::diagnostics::{Error, Result};
use crate::infrastructure::index::cached::Sql as Connection;
use crate::infrastructure::index::dependencies::journal::Journal;
use crate::infrastructure::index::relations::bulk::Edge;
use rusqlite::params;

pub(super) fn flush(
    c: &Connection,
    full: bool,
    journal: Journal<'_>,
    edges: Option<crate::infrastructure::index::relations::bulk::Buffer>,
    jobs: usize,
) -> Result<()> {
    journal.publish(jobs > 1 && edges.is_some(), || {
        if let Some(buffer) = edges {
            let _span = tracing::info_span!("publish_relationships").entered();
            buffer.publish(c)?;
        }
        Ok(())
    })?;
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
                "SELECT COALESCE((SELECT canonical_id FROM symbol_aliases WHERE symbol_id=?1),?1)",
                [source],
                |r| r.get(0),
            )?;
        }
        let (count, external_count) = if let Some(ram) = &mut self.ram {
            // Match resolution_candidates' integer key and the (scope,key)
            // index on resolution_externals. Nested scopes are not results.
            ram.ids.sort_unstable();
            ram.ids.dedup();
            ram.external.retain(|(scope, _)| *scope == 0);
            ram.external.sort_unstable();
            ram.external.dedup();
            (
                ram.ids.len().min(2) as i64,
                ram.external.len().min(2) as i64,
            )
        } else {
            let counts = self.prepared.counts()?;
            if counts.0 > 0 {
                self.native_macro_candidates(context)?;
            }
            self.recovered_source_candidates(context)?;
            counts
        };
        let key = format!(
            "{}:{}:{scope}:{expression}",
            context.language.as_str(),
            context.module
        );
        if let Some(ram) = &self.ram {
            // Commit only after the last evidence key fits. The journal owns
            // the final copy, so it need not travel through the scratch vector.
            ram.commit(self.prepared, self.origin_file, fact, &key, count > 0)?;
        } else {
            self.dependency("expression", &key, count > 0)?;
        }
        let mut memory = if let Some(buffer) = &self.prepared.buffer {
            let mut buffer = buffer
                .try_borrow_mut()
                .map_err(|_| Error::operation("relationship publication already active"))?;
            if let Some(ram) = &mut self.ram {
                Some((ram, buffer))
            } else {
                // Earlier facts must reach staging before this SQL lookup.
                buffer.spill(self.connection)?;
                None
            }
        } else if self.ram.is_some() {
            return Err(Error::operation("missing relationship buffer"));
        } else {
            None
        };
        let edge = |state, reason| Edge {
            file: self.origin_file,
            fact,
            source,
            target: None,
            external: None,
            state,
            rule: self.rule,
            reason,
        };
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
            if let Some((ram, buffer)) = &mut memory {
                for &target in &ram.ids {
                    if state == "resolved"
                        && matches!(self.relation, "inherits" | "implements" | "mixes_in")
                    {
                        ram.catalog.record_base(source, target);
                    }
                    buffer.push(
                        self.connection,
                        Edge {
                            target: Some(target),
                            ..edge(state, reason)
                        },
                    )?;
                }
            } else {
                output
                    .internal
                    .execute(params![fact, source, state, self.rule, reason])?;
            }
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
            if let Some((ram, buffer)) = &mut memory {
                for (_, key) in ram.external.drain(..) {
                    buffer.push(
                        self.connection,
                        Edge {
                            external: Some(key),
                            ..edge(state, Some(reason))
                        },
                    )?;
                }
            } else {
                output
                    .external
                    .execute(params![fact, source, state, self.rule, reason])?;
            }
        } else if count == 0 {
            let reason = self
                .reason
                .unwrap_or("no matching binding or explicit module definition");
            if let Some((_, buffer)) = &mut memory {
                buffer.push(self.connection, edge("unresolved", Some(reason)))?;
            } else {
                output
                    .unresolved
                    .execute(params![fact, source, self.rule, reason])?;
            }
        }
        Ok(())
    }
}
