// Purpose: 공개 세대의 파일·관계 통계와 입력 진단 범주 조회.
// Pattern: Storage Adapter.
// Usage: analysis는 commit 전에 refresh하고 읽기 snapshot은 read를 호출.
// Related: crates/kodstar-core/src/infrastructure/index/schema.rs, crates/kodstar-core/src/application/analysis/mod.rs.

use super::schema::{coverage as stats, diagnostics, metadata};
use crate::domain::diagnostics::{Coverage, Error, Result};
use crate::infrastructure::orm;
use diesel::{dsl::exists, prelude::*};
use rusqlite::{Connection, OptionalExtension};
pub(crate) mod delta;
pub(crate) mod inputs;

#[derive(Clone, Copy)]
pub(crate) enum Update {
    Files,
    Selected,
    All,
    Projected(super::links::Counts),
}
#[cfg(test)]
mod tests;

pub(crate) fn refresh(c: &Connection, generation: i64, update: Update) -> Result<()> {
    let input = inputs::read(c)?;
    let previous: Option<(i64, i64)> = if matches!(update, Update::All | Update::Projected(_)) {
        None
    } else {
        orm::one(
            c,
            stats::table
                .inner_join(metadata::table.on(metadata::generation.eq(stats::generation)))
                .filter(stats::singleton.eq(1))
                .filter(metadata::singleton.eq(1))
                .select((stats::relationships, stats::unresolved)),
        )
        .optional()?
    };
    let retained = match (update, previous) {
        (Update::Projected(counts), _) => Some((counts.resolved, counts.unresolved)),
        (Update::Files, prior) => prior,
        (Update::Selected, Some((relations, unresolved))) => delta::difference(c)?
            .map(|(a, b)| -> Result<_> {
                let relations = relations.checked_add(a).filter(|n| *n >= 0);
                let unresolved = unresolved.checked_add(b).filter(|n| *n >= 0);
                relations.zip(unresolved).ok_or_else(|| {
                    crate::domain::diagnostics::Error::operation(
                        "incremental relationship coverage is inconsistent",
                    )
                })
            })
            .transpose()?,
        _ => None,
    };
    let (relationships, unresolved) = match retained {
        Some(value) => value,
        None => c.query_row(
            "SELECT COUNT(*) FILTER (WHERE resolution='resolved'),
                    COUNT(DISTINCT fact_id) FILTER (WHERE resolution IN ('unresolved','ambiguous'))
             FROM relationships",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?,
    };
    let count = |value: u64| {
        i64::try_from(value).map_err(|_| Error::operation("coverage exceeds SQLite integer range"))
    };
    orm::execute(
        c,
        diesel::replace_into(stats::table).values((
            stats::singleton.eq(1),
            stats::generation.eq(generation),
            stats::scanned_files.eq(count(input.scanned)?),
            stats::analyzed_files.eq(count(input.analyzed)?),
            stats::skipped_files.eq(count(input.skipped)?),
            stats::unsupported_files.eq(count(input.unsupported)?),
            stats::source_bytes.eq(count(input.bytes)?),
            stats::symbols.eq(count(input.symbols)?),
            stats::relationships.eq(relationships),
            stats::unresolved.eq(unresolved),
        )),
    )?;
    inputs::finish(c)
}

#[derive(Queryable)]
struct Totals {
    scanned: i64,
    analyzed: i64,
    skipped: i64,
    unsupported: i64,
    bytes: i64,
    symbols: i64,
    relationships: i64,
    unresolved: i64,
    diagnostics: bool,
}

pub(crate) fn read(connection: &Connection) -> Result<Coverage> {
    let totals: Totals = orm::one(
        connection,
        stats::table
            .inner_join(metadata::table.on(metadata::generation.eq(stats::generation)))
            .filter(stats::singleton.eq(1))
            .filter(metadata::singleton.eq(1))
            .select((
                stats::scanned_files,
                stats::analyzed_files,
                stats::skipped_files,
                stats::unsupported_files,
                stats::source_bytes,
                stats::symbols,
                stats::relationships,
                stats::unresolved,
                exists(diagnostics::table.select(diagnostics::file_id)),
            )),
    )?;
    let count =
        |value: i64| u64::try_from(value).map_err(|_| Error::operation("negative coverage count"));
    let mut coverage = Coverage {
        scanned_files: count(totals.scanned)?,
        analyzed_files: count(totals.analyzed)?,
        skipped_files: count(totals.skipped)?,
        unsupported_files: count(totals.unsupported)?,
        source_bytes: count(totals.bytes)?,
        symbols: count(totals.symbols)?,
        relationships: count(totals.relationships)?,
        unresolved: count(totals.unresolved)?,
        ..Coverage::default()
    };
    // The common clean snapshot needs no DISTINCT sets. A file can belong to
    // multiple categories, but multiple diagnoses within one category count once.
    if totals.diagnostics {
        diagnostics_for(
            connection,
            &mut coverage,
            "diagnostics WHERE code<>'unsupported_input'",
        )?;
    }
    Ok(coverage)
}

fn diagnostics_for(c: &Connection, coverage: &mut Coverage, source: &str) -> Result<u64> {
    let sql = format!("SELECT COUNT(DISTINCT file_id) FILTER (WHERE code IN
                ('source_syntax_error','source_encoding_error','source_analysis_limit',
                 'unsupported_source_construct','configuration_invalid')),
             COUNT(DISTINCT file_id) FILTER (WHERE code IN ('source_syntax_partial','source_macro_incomplete')),
             COUNT(DISTINCT file_id) FILTER (WHERE code IN ('source_fragment_context','erlang_open_clause','unexpanded_native_macros','source_external_macro')),
             COUNT(DISTINCT file_id) FILTER (WHERE code IN ('configuration_incomplete','external_configuration')),
             COUNT(DISTINCT file_id) FILTER (WHERE code='native_macro_model'),
             COUNT(DISTINCT file_id) FILTER (WHERE code='file_size_limit')
             FROM {source}");
    let limited: u64;
    (
        coverage.failed_files,
        coverage.partial_files,
        coverage.fragment_files,
        coverage.configuration_incomplete_files,
        coverage.modeled_macro_files,
        limited,
    ) = c.query_row(&sql, [], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
        ))
    })?;
    Ok(limited)
}

// Only narrow a syntax diagnostic when extraction proved the affected
// bodies. A missing file or uncertain enclosing scope remains file-wide.
pub(crate) fn scoped(c: &Connection) -> Result<Coverage> {
    let mut out = Coverage::default();
    let limited = diagnostics_for(c, &mut out, "(SELECT d.file_id,d.code FROM diagnostics d
        CROSS JOIN q_scope_files q ON q.id=d.file_id
        WHERE d.code<>'unsupported_input' AND (
          q.whole OR d.code NOT IN ('source_syntax_partial','source_fragment_context','erlang_open_clause','source_external_macro')
          OR (d.code='source_syntax_partial' AND (
            NOT EXISTS(SELECT 1 FROM bindings_rows b WHERE b.file_id=d.file_id
                  AND b.kind=(SELECT id FROM atoms WHERE value='damaged_body'))
            OR EXISTS(SELECT 1 FROM bindings_rows b
                 JOIN symbols_rows s ON s.file_id=b.file_id
                 JOIN q_scope_ids x ON x.id=s.id
                 WHERE b.file_id=d.file_id AND b.kind=(SELECT id FROM atoms WHERE value='damaged_body')
                 AND b.start_byte<s.end_byte AND b.end_byte>s.start_byte)))
          OR (d.code IN ('source_fragment_context','erlang_open_clause','source_external_macro') AND
            (d.line IS NULL OR EXISTS(SELECT 1 FROM symbols_rows s
                JOIN q_scope_ids x ON x.id=s.id WHERE s.file_id=d.file_id AND d.line BETWEEN s.line AND s.end_line)))
        ))")?;
    out.skipped_files = out.failed_files + limited;
    Ok(out)
}
