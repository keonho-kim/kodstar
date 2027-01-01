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
    cancel: &crate::Cancellation,
) -> Result<()> {
    journal.publish(jobs > 1 && edges.is_some(), || {
        if let Some(buffer) = edges {
            let _span = tracing::info_span!("publish_relationships").entered();
            buffer.publish(c)?;
        }
        Ok(())
    })?;
    flush_relationships(c, full.then_some(cancel))?;

    crate::infrastructure::index::dictionary::retirement::run(c)?;
    crate::infrastructure::index::dictionary::routing::collect(c)?;

    c.execute_batch("DELETE FROM relation_prior;")?;
    Ok(())
}

pub(super) fn flush_relationships(
    c: &Connection,
    full: Option<&crate::Cancellation>,
) -> Result<()> {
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
    if let Some(cancel) = full {
        crate::infrastructure::index::relations::publish_full(c, cancel)?;
    } else {
        crate::infrastructure::index::relations::publish(c, false)?;
    }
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
        if self.allocation && !self.candidate_only {
            self.rule = "factory_allocation";
            self.reason = Some("all modeled factory exits construct the same receiver type");
        }
        let mut source = self.source_override.unwrap_or(source);
        if merged {
            source = if let Some(id) = self
                .prepared
                .catalog
                .as_ref()
                .and_then(|g| g.canonical(source))
            {
                id
            } else {
                self.connection.cached_row(
                "SELECT COALESCE((SELECT canonical_id FROM symbol_aliases WHERE symbol_id=?1),?1)",
                [source],
                |r| r.get(0),
            )?
            };
        }
        let (count, external_count, first) = if let Some(ram) = &mut self.ram {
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
                None,
            )
        } else {
            if !self.pending_external.is_empty()
                && self
                    .prepared
                    .buffer
                    .as_ref()
                    .is_none_or(|b| b.borrow().spilled())
            {
                self.materialize_externals()?;
            }
            let mut counts = self.prepared.counts()?;
            // Empty results and one canonical target need no staging-table rewrite.
            if merged
                && counts.0 > 0
                && !(counts.0 == 1
                    && counts.2.is_some_and(|id| {
                        self.prepared.catalog.as_ref().and_then(|g| g.canonical(id)) == Some(id)
                    }))
            {
                identities::candidates(self.connection)?;
                counts = self.prepared.counts()?;
            }
            if !self.pending_external.is_empty() {
                counts.1 = self.pending_external.len().min(2) as i64;
            }
            if counts.0 > 0 {
                self.native_macro_candidates(context)?;
            }
            self.recovered_source_candidates(context, source, counts.0, counts.2)?;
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
        let mut memory = self
            .prepared
            .buffer
            .as_ref()
            .map(|buffer| {
                buffer
                    .try_borrow_mut()
                    .map_err(|_| Error::operation("relationship publication already active"))
            })
            .transpose()?;
        if self.ram.is_some() && memory.is_none() {
            return Err(Error::operation("missing relationship buffer"));
        }
        // Once ordinary SQL rows have spilled, SQLite can copy all targets
        // directly. The Rust-only path still owns its target vector.
        if self.ram.is_none() && memory.as_ref().is_some_and(|b| b.spilled()) {
            memory = None;
        }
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
        // Forwarding proves a directive reference independently of the
        // possible callee. They are not two competing overloads.
        if let Some((id, conditional)) = self.forwarded_from {
            let state = if conditional { "candidate" } else { "resolved" };
            if let Some(buffer) = &mut memory {
                buffer.push(
                    self.connection,
                    Edge {
                        target: Some(id),
                        rule: "native_macro_definition",
                        ..edge(state, None)
                    },
                )?;
            } else {
                self.connection.cached_execute(
                    "INSERT INTO resolution_relationships(fact_id,source_id,target_id,resolution,rule)
                     VALUES(?1,?2,?3,?4,'native_macro_definition')",params![fact,source,id,state])?;
            }
        }
        // A nested macro contributes to this invocation independently of
        // which outer definition was selected. Preserve the outer resolution.
        if matches!(
            self.rule,
            "native_macro_definition" | "native_header_contract"
        ) && self.prepared.native_macros
            && expression.starts_with("@native-macro:")
        {
            let mut nested=self.connection.cached_prepare(
                "SELECT e.target,a.value,e.conditional,s.file_id,e.operand FROM macro_expansions e JOIN symbols_rows s ON s.id=e.target
                 JOIN atoms a ON a.id=s.name WHERE e.fact=?1
                 AND NOT EXISTS(SELECT 1 FROM resolution_candidates c WHERE c.id=e.target)
                 ORDER BY e.target")?;
            let mut rows = nested.query([fact])?;
            while let Some(row) = rows.next()? {
                let target: i64 = row.get(0)?;
                let operand: bool = row.get(4)?;
                let rule = if operand {
                    "native_macro_operand"
                } else {
                    "native_macro_expansion"
                };
                self.dependency(
                    if operand {
                        "header_name"
                    } else {
                        "native_macro"
                    },
                    row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?,
                    true,
                )?;
                let uncertain = self.candidate_only
                    || count != 1
                    || row.get::<_, bool>(2)?
                    || self.prepared.quality.may_be_partial(row.get(3)?);
                let (state, reason) =
                    if operand && !self.prepared.quality.may_be_partial(context.id) {
                        (
                            "inferred",
                            Some("unique preceding type used by a visible macro contract"),
                        )
                    } else if uncertain {
                        (
                            "candidate",
                            Some("nested replacement depends on the selected macro context"),
                        )
                    } else {
                        ("resolved", None)
                    };
                if let Some(buffer) = &mut memory {
                    buffer.push(
                        self.connection,
                        Edge {
                            target: Some(target),
                            rule,
                            ..edge(state, reason)
                        },
                    )?;
                } else {
                    self.connection.cached_execute(
                        "INSERT INTO resolution_relationships(fact_id,source_id,target_id,resolution,rule,reason)
                         VALUES(?1,?2,?3,?4,?6,?5)",
                        params![fact,source,target,state,reason,rule])?;
                }
            }
        }
        let ambiguous = count + external_count > 1;
        if count > 0 {
            // Only a unique target with independent structural evidence
            // can enter the default graph. Recovery and ambiguity take priority.
            let (state, reason) = if ambiguous {
                (
                    "ambiguous",
                    Some("multiple internal or external matching definitions"),
                )
            } else if self.candidate_only {
                ("candidate", self.reason)
            } else if matches!(
                self.rule,
                "native_macro_forward"
                    | "cpp_visible_field_type"
                    | "literal_http_route"
                    | "contract_identity"
                    | "component_callback"
                    | "static_member_invocation"
                    | "injected_member"
                    | "factory_allocation"
                    | "guarded_macro_alias"
            ) {
                ("inferred", self.reason)
            } else {
                ("resolved", None)
            };
            if let (Some(ram), Some(buffer)) = (&mut self.ram, &mut memory) {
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
            } else if let Some(buffer) = &mut memory {
                let mut push = |id| {
                    buffer.push(
                        self.connection,
                        Edge {
                            target: Some(id),
                            ..edge(state, reason)
                        },
                    )
                };
                if let Some(target) = first.filter(|_| count == 1) {
                    push(target)?;
                } else {
                    let mut targets = self
                        .connection
                        .cached_prepare("SELECT id FROM resolution_candidates ORDER BY id")?;
                    let mut rows = targets.query([])?;
                    while let Some(row) = rows.next()? {
                        push(row.get(0)?)?;
                    }
                }
            } else {
                output
                    .internal
                    .execute(params![fact, source, state, self.rule, reason])?;
                if self.prepared.member_bases
                    && self.prepared.csharp.is_some()
                    && state == "resolved"
                    && matches!(self.relation, "inherits" | "implements" | "mixes_in")
                {
                    self.connection.cached_execute(
                        "INSERT OR IGNORE INTO resolution_member_bases
                         SELECT ?1,id,?2 FROM resolution_candidates",
                        params![source, fact],
                    )?;
                }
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
            if let (Some(ram), Some(buffer)) = (&mut self.ram, &mut memory) {
                for (_, key) in ram.external.drain(..) {
                    buffer.push(
                        self.connection,
                        Edge {
                            external: Some(key),
                            ..edge(state, Some(reason))
                        },
                    )?;
                }
            } else if let Some(buffer) = &mut memory
                && !self.pending_external.is_empty()
            {
                for key in self.pending_external.drain(..) {
                    buffer.push(
                        self.connection,
                        Edge {
                            external: Some(key),
                            ..edge(state, Some(reason))
                        },
                    )?;
                }
            } else if let Some(buffer) = &mut memory {
                let mut external = self.connection.cached_prepare(
                    "SELECT key FROM resolution_externals WHERE scope=0 ORDER BY key",
                )?;
                let mut rows = external.query([])?;
                while let Some(row) = rows.next()? {
                    buffer.push(
                        self.connection,
                        Edge {
                            external: Some(row.get(0)?),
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
            if let Some(buffer) = &mut memory {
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
