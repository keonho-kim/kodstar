// Purpose: 저장된 구문 정보를 제한된 묶음으로 읽고 기반 관계부터 해석해 기록.
// Pattern: Streaming Resolver.
// Usage: resolve가 전체 또는 변경 범위를 선택해 한 분석 트랜잭션에서 실행한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/prepared.rs, crates/kodstar-core/src/application/analysis/resolve/publication.rs.

use super::atoms::Atoms;
use super::{FileContext, Lookup, callable_values, context, inputs, prepared::Prepared};
use crate::domain::{
    cancellation::Cancellation, diagnostics::Result, languages::Language, relations::RelationKind,
    resolve::documentation, results::Progress,
};
use crate::infrastructure::index::cached::Sql as Connection;
use rusqlite::Statement;
mod local;
mod ordering;
mod parallel;
mod scan;
mod transfer;
use scan::Scan;

struct Input {
    fact: i64,
    file: i64,
    scope: u32,
    expression: smol_str::SmolStr,
    atom: i64,
    relation: RelationKind,
    position: usize,
    source: i64,
    language: Language,
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Bases,
    StagedBases,
    Remaining,
}

impl Phase {
    fn query(self, full: bool, raw: bool) -> String {
        let selected = if full {
            ""
        } else {
            "AND f.id IN (SELECT id FROM affected_facts)"
        };
        let operator = match self {
            Self::Bases | Self::StagedBases => "IN",
            Self::Remaining => "NOT IN",
        };
        let (source, filter) = if raw {
            // Raw rows are used by the Rust index or after all base facts
            // (including synthesized Go interface evidence) have been excluded.
            ("SELECT f.id,f.file_id,f.scope_id,f.expression,f.relation,f.start_byte,f.source_id,f.language
              FROM facts_rows f", "")
        } else {
            (
                "SELECT f.id,f.file_id,f.scope_id,e.value,r.value,f.start_byte,f.source_id,l.value,f.expression
              FROM facts_rows f LEFT JOIN atoms e ON e.id=f.expression
              LEFT JOIN atoms r ON r.id=f.relation LEFT JOIN atoms l ON l.id=f.language",
                "AND NOT (l.value='go' AND r.value='implements' AND e.value LIKE '@go-interface:%')",
            )
        };
        format!("{source} WHERE f.id>?1 AND f.id<=?3 {selected}
            AND f.relation {operator} (SELECT id FROM atoms WHERE value IN ('inherits','implements','mixes_in'))
            {filter}
            ORDER BY f.id LIMIT ?2")
    }
}

pub(super) fn run<'conn>(
    connection: &Connection<'conn>,
    cancel: &Cancellation,
    prepared: &mut Prepared<'conn>,
    merged: bool,
    full: bool,
    jobs: usize,
    progress: &mut dyn FnMut(&Progress) -> Result<()>,
) -> Result<()> {
    let _span = tracing::info_span!("resolve_facts").entered();
    super::namespaces::prepare_jvm(connection)?;
    prepared.prepare_csharp(connection, cancel)?;
    prepared.reuse.get_mut().enable();
    let mut processed = 0u64;
    let mut memory = 0u64;

    if merged || prepared.quality.partial() {
        prepared.index = None;
        prepared.buffer = None;
    }
    let stage = full && prepared.index.is_none();
    let csharp=stage && prepared.csharp.is_some() && connection.cached_row(
        "SELECT NOT EXISTS(SELECT 1 FROM relation_prior) AND NOT EXISTS(
           SELECT 1 FROM facts_rows
           WHERE relation IN (SELECT id FROM atoms WHERE value IN ('inherits','implements','mixes_in'))
             AND language IS NOT (SELECT id FROM atoms WHERE value='csharp'))",
        [],|row|row.get::<_,bool>(0))?;
    let bases = if csharp {
        // C# can refer to previously resolved bases. Mirror just the resolved
        // edges in order, then publish all alternatives as a single batch.
        prepared.member_bases = super::members::prepare(connection)?;
        Phase::StagedBases
    } else if stage && super::php::independent_bases(connection)? {
        Phase::StagedBases
    } else {
        Phase::Bases
    };
    for phase in [bases, Phase::Remaining] {
        if phase == Phase::Remaining {
            if let Some(buffer) = prepared.buffer.as_mut() {
                buffer.get_mut().finish_bases();
            } else {
                if full {
                    prepared.member_bases = super::members::prepare(connection)?;
                    prepared.share_declarations(connection, cancel)?;
                    prepared.buffer_results(cancel, 16 << 20)?;
                }
                super::php::traits::prepare(connection, prepared, cancel)?;
            }
        }
        let mut after = 0;
        if let Some(index) = &prepared.index {
            let atoms = index.atoms.as_ref();
            let mut facts = connection.cached_prepare(&phase.query(full, atoms.is_some()))?;
            let mut rows = facts.query([0i64, -1, i64::MAX])?;
            let mut fallback = false;
            while let Some(row) = rows.next()? {
                cancel.check()?;
                let item = Input::read(row, atoms)?;
                let file = index.context(item.file)?;
                if !item.documentation() {
                    match item.resolve(connection, prepared, file, phase, false, true) {
                        Ok(()) => memory += 1,
                        Err(e) if super::rust::work::deferred(&e) => {
                            fallback = true;
                            break;
                        }
                        Err(e) => return Err(e),
                    }
                }
                processed += 1;
                after = item.fact;
                if processed.is_multiple_of(128) {
                    progress(&Progress::task(
                        "resolve",
                        file.path.to_string_lossy().into_owned(),
                        Some(format!("{processed} facts checked")),
                    ))?;
                }
            }
            drop(rows);
            if !fallback {
                continue;
            }
            prepared.index = None;
            if let Some(buffer) = prepared.buffer.take() {
                buffer.into_inner().resume_sql(connection)?;
            }
        }
        let scan = Scan {
            phase,
            merged,
            full,
            after,
            end: i64::MAX,
        };
        let parallel = if phase == Phase::Remaining && full && jobs > 1 && after == 0 {
            parallel::resolve(
                connection, prepared, cancel, scan, jobs, processed, progress,
            )?
        } else {
            None
        };
        processed = match parallel {
            Some(n) => n,
            None => scan.run(connection, prepared, cancel, processed, progress)?,
        };
        if phase == Phase::StagedBases {
            super::publication::flush_relationships(connection, Some(cancel))?;
        }
    }
    tracing::info!(processed, memory, "relationship inputs");
    let reuse = prepared.reuse.get_mut();
    tracing::info!(
        binding_hits = reuse.hits,
        binding_misses = reuse.misses,
        "binding reuse"
    );
    Ok(())
}

impl Input {
    fn read(row: &rusqlite::Row<'_>, atoms: Option<&Atoms>) -> rusqlite::Result<Self> {
        let (expression, relation, language) = match atoms {
            Some(table) => (
                table.get(row.get(3)?)?,
                table.get(row.get(4)?)?,
                parse(table.get(row.get(7)?)?, 7)?,
            ),
            None => (
                row.get_ref(3)?.as_str()?,
                row.get_ref(4)?.as_str()?,
                parse(row.get_ref(7)?.as_str()?, 7)?,
            ),
        };
        Ok(Self {
            fact: row.get(0)?,
            file: row.get(1)?,
            scope: row.get(2)?,
            expression: expression.into(),
            atom: row.get(if atoms.is_some() { 3 } else { 8 })?,
            relation: parse(relation, 4)?,
            position: row.get(5)?,
            source: row.get(6)?,
            language,
        })
    }

    fn documentation(&self) -> bool {
        self.relation == RelationKind::References
            && documentation::reference(&self.expression).is_some()
    }
    fn resolve<'conn>(
        &self,
        connection: &Connection<'conn>,
        prepared: &Prepared<'conn>,
        file: &FileContext,
        phase: Phase,
        merged: bool,
        in_memory: bool,
    ) -> Result<()> {
        // Contract identities already have a dedicated index. A single
        // protocol lookup must not evict the lexical graph for subsequent calls.
        let in_memory = in_memory
            && !(self.relation == RelationKind::DependsOn
                && crate::domain::semantic::Key::split(&self.expression).is_some());
        if !in_memory {
            prepared.clear()?;
        }
        let mut lookup = Lookup::new(
            connection,
            prepared,
            file,
            Some(self.source),
            Some(self.fact),
            self.relation.as_str(),
            &self.expression,
        );
        lookup.position = Some(self.position);
        lookup.expression_atom = Some(self.atom);
        if in_memory {
            // Other embedded languages and format-specific markers require
            // their own SQL adapters. Never partially interpret such an input.
            if (self.expression.starts_with('@')
                && ![
                    "@module:",
                    "@address:",
                    "@impl:",
                    "@local:",
                    "@constructor:",
                    "@result:",
                    "@file:",
                    "@package:",
                    "@rootfile:",
                    "@packagefile:",
                ]
                .iter()
                .any(|prefix| self.expression.starts_with(prefix)))
                || matches!(
                    self.relation.as_str(),
                    "http_request" | "renders" | "handles"
                )
            {
                return Err(super::rust::work::fallback());
            }
            lookup.ram = prepared.index.as_ref().map(super::rust::work::Work::new);
        }
        let scope = self.scope;
        let position = self.position;
        let expression = self.expression.as_str();
        lookup.ejs_context(file, scope)?;
        let origin = lookup.callable_value_origin(file, scope, position)?;
        if origin == callable_values::ValueOrigin::Unproven {
            return Ok(());
        }
        match lookup.input(file, expression, scope, position)? {
            inputs::Disposition::Discarded => return Ok(()),
            inputs::Disposition::Handled => {}
            inputs::Disposition::Unhandled => {
                if let Some(import) = expression.strip_prefix("@module:") {
                    let (module, name) = import
                        .split_once('#')
                        .map_or((import, None), |(m, n)| (m, Some(n)));
                    lookup.module(file, scope, module, name, 0)?;
                } else {
                    lookup.expression(file, scope, position, expression, 0)?;
                }
            }
        }
        lookup.literal_overload(scope, position)?;
        if !lookup.callable_value_targets(origin, expression)? {
            return Ok(());
        }
        lookup.lisp_method_candidates()?;
        lookup.ruby_dispatch()?;
        let output = if phase == Phase::Bases {
            &prepared.immediate
        } else {
            &prepared.staged
        };
        lookup.publish(file, scope, self.source, expression, merged, output)
    }
}

// Close the SQLite cursor before resolving a batch and writing its results.
fn read_batch(
    statement: &mut Statement<'_>,
    after: i64,
    end: i64,
    budget: usize,
    atoms: Option<&Atoms>,
) -> rusqlite::Result<Vec<Input>> {
    let capacity = (budget / std::mem::size_of::<Input>()).clamp(1, 128);
    let mut batch = Vec::with_capacity(capacity);
    let mut bytes = batch.capacity() * std::mem::size_of::<Input>();
    let mut rows = statement.query(rusqlite::params![after, capacity, end])?;
    while let Some(row) = rows.next()? {
        let payload = match atoms {
            Some(table) => table.get(row.get(3)?)?.len(),
            None => row.get_ref(3)?.as_str()?.len(),
        };
        // Preserve one accepted large fact; never retain a second row beyond the batch budget.
        if !batch.is_empty() && bytes.saturating_add(payload) > budget {
            break;
        }
        let item = Input::read(row, atoms)?;
        bytes = bytes.saturating_add(payload);
        batch.push(item);
    }
    Ok(batch)
}

fn parse<T: std::str::FromStr<Err = crate::domain::diagnostics::Error>>(
    value: &str,
    column: usize,
) -> rusqlite::Result<T> {
    value.parse().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(column, rusqlite::types::Type::Text, Box::new(e))
    })
}
