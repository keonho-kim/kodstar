// Purpose: 저장된 구문 정보를 제한된 묶음으로 읽고 기반 관계부터 해석해 기록.
// Pattern: Streaming Resolver.
// Usage: resolve가 전체 또는 변경 범위를 선택해 한 분석 트랜잭션에서 실행한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/prepared.rs, crates/kodstar-core/src/application/analysis/resolve/publication.rs.

use super::{FileContext, Lookup, callable_values, context, inputs, prepared::Prepared};
use crate::domain::{
    cancellation::Cancellation, diagnostics::Result, languages::Language, relations::RelationKind,
    resolve::documentation, results::Progress,
};
use crate::infrastructure::index::cached::Sql as Connection;
use rusqlite::Statement;

struct Input {
    fact: i64,
    file: i64,
    scope: u32,
    expression: smol_str::SmolStr,
    relation: RelationKind,
    position: usize,
    source: i64,
    language: Language,
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Bases,
    Remaining,
}

impl Phase {
    fn query(self, full: bool) -> String {
        let selected = if full {
            ""
        } else {
            "AND id IN (SELECT id FROM affected_facts)"
        };
        let operator = match self {
            Self::Bases => "IN",
            Self::Remaining => "NOT IN",
        };
        format!("SELECT id,file_id,scope_id,expression,relation,start_byte,source_id,language
            FROM facts WHERE id>?1 {selected}
            AND relation_id {operator} (SELECT id FROM atoms WHERE value IN ('inherits','implements','mixes_in'))
            AND NOT (language_id IN (SELECT id FROM atoms WHERE value='go')
                AND relation_id IN (SELECT id FROM atoms WHERE value='implements')
                AND expression LIKE '@go-interface:%')
            ORDER BY id LIMIT ?2")
    }
}

pub(super) fn run<'conn>(
    connection: &Connection<'conn>,
    cancel: &Cancellation,
    prepared: &mut Prepared<'conn>,
    merged: bool,
    full: bool,
    progress: &mut dyn FnMut(&Progress) -> Result<()>,
) -> Result<()> {
    let _span = tracing::info_span!("resolve_facts").entered();
    prepared.begin_facts(full, cancel)?;
    let budget = (connection.limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH)? as usize / 16)
        .clamp(1024, 65536);
    let mut processed = 0u64;
    let mut current: Option<FileContext> = None;
    for phase in [Phase::Bases, Phase::Remaining] {
        // Member lookup can use the immutable index only once all bases are visible.
        if phase == Phase::Remaining && full && !merged {
            prepared.build_index(connection, cancel)?;
        }
        let mut facts = connection.cached_prepare(&phase.query(full))?;
        let mut after = 0;
        loop {
            let batch = read_batch(&mut facts, after, budget)?;
            if batch.is_empty() {
                break;
            }
            for item in batch {
                cancel.check()?;
                processed += 1;
                after = item.fact;
                if item.relation == RelationKind::References
                    && documentation::reference(&item.expression).is_some()
                {
                    continue;
                }
                if current
                    .as_ref()
                    .is_none_or(|c| c.id != item.file || c.language != item.language)
                {
                    current = context(connection, item.file, Some(item.language))?;
                    let lexical = prepared.lexical.get_mut();
                    if item.language == Language::Rust {
                        lexical.load(connection, item.file, prepared.lexical_limit)?;
                    } else {
                        *lexical = Default::default();
                    }
                }
                if let Some(file) = &current {
                    item.resolve(connection, prepared, file, phase, merged)?;
                }
            }
            if let Some(file) = &current {
                prepared.journal.get_mut().flush()?;
                progress(&Progress::task(
                    "resolve",
                    file.path.to_string_lossy().into_owned(),
                    Some(format!("{processed} facts checked")),
                ))?;
            }
        }
    }
    let reuse = prepared.reuse.get_mut();
    tracing::info!(
        binding_hits = reuse.hits,
        binding_misses = reuse.misses,
        "binding reuse"
    );
    Ok(())
}

impl Input {
    fn resolve<'conn>(
        &self,
        connection: &Connection<'conn>,
        prepared: &Prepared<'conn>,
        file: &FileContext,
        phase: Phase,
        merged: bool,
    ) -> Result<()> {
        prepared.clear()?;
        let mut lookup = Lookup::new(
            connection,
            prepared,
            file,
            Some(self.source),
            Some(self.fact),
            self.relation.as_str(),
            &self.expression,
        );
        let scope = self.scope;
        let position = self.position;
        let expression = self.expression.as_str();
        lookup.ejs_context(file, scope)?;
        let origin = lookup.callable_value_origin(file, scope, position)?;
        if origin == callable_values::ValueOrigin::Unproven {
            return Ok(());
        }
        match lookup.input(file, expression)? {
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
        if !lookup.callable_value_targets(origin, expression)? {
            return Ok(());
        }
        lookup.lisp_method_candidates()?;
        lookup.ruby_dispatch()?;
        let output = prepared.publications(phase == Phase::Bases);
        lookup.publish(file, scope, self.source, expression, merged, output)
    }
}

// Close the SQLite cursor before resolving a batch and writing its results.
fn read_batch(
    statement: &mut Statement<'_>,
    after: i64,
    budget: usize,
) -> rusqlite::Result<Vec<Input>> {
    let capacity = (budget / std::mem::size_of::<Input>()).clamp(1, 128);
    let mut batch = Vec::with_capacity(capacity);
    let mut bytes = batch.capacity() * std::mem::size_of::<Input>();
    let mut rows = statement.query(rusqlite::params![after, capacity])?;
    while let Some(row) = rows.next()? {
        let expression = row.get_ref(3)?.as_str()?;
        let payload = expression.len();
        // Preserve one accepted large fact; never retain a second row beyond the batch budget.
        if !batch.is_empty() && bytes.saturating_add(payload) > budget {
            break;
        }
        let item = Input {
            fact: row.get(0)?,
            file: row.get(1)?,
            scope: row.get(2)?,
            expression: expression.into(),
            relation: parse(row, 4)?,
            position: row.get(5)?,
            source: row.get(6)?,
            language: parse(row, 7)?,
        };
        bytes = bytes.saturating_add(payload);
        batch.push(item);
    }
    Ok(batch)
}

fn parse<T: std::str::FromStr<Err = crate::domain::diagnostics::Error>>(
    row: &rusqlite::Row<'_>,
    column: usize,
) -> rusqlite::Result<T> {
    row.get_ref(column)?.as_str()?.parse().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(column, rusqlite::types::Type::Text, Box::new(e))
    })
}
