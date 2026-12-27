// Purpose: 공개 세대의 파일·관계 통계와 입력 진단 범주 조회.
// Pattern: Storage Adapter.
// Usage: analysis는 commit 전에 refresh하고 읽기 snapshot은 read를 호출.
// Related: crates/kodstar-core/src/infrastructure/index/schema.rs, crates/kodstar-core/src/application/analysis/mod.rs.

use super::schema::{coverage as stats, diagnostics, metadata, native_analysis};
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
    native: bool,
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
                exists(native_analysis::table.select(native_analysis::file_id)),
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
        (coverage.failed_files, coverage.partial_files, coverage.fragment_files,
         coverage.configuration_incomplete_files) = connection.query_row(
            "SELECT COUNT(DISTINCT file_id) FILTER (WHERE code IN
                ('source_syntax_error','source_encoding_error','source_analysis_limit',
                 'unsupported_source_construct','configuration_invalid')),
             COUNT(DISTINCT file_id) FILTER (WHERE code IN ('source_syntax_partial','source_macro_incomplete')),
             COUNT(DISTINCT file_id) FILTER (WHERE code IN ('source_fragment_context','unexpanded_native_macros')),
             COUNT(DISTINCT file_id) FILTER (WHERE code IN ('configuration_incomplete','external_configuration'))
             FROM diagnostics",
            [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
    }
    if totals.native {
        (coverage.native_incomplete_files, coverage.native_limited_files) = connection.query_row(
            "SELECT COALESCE(SUM(status='incomplete'),0),COALESCE(SUM(status='limited'),0) FROM native_analysis",
            [], |r| Ok((r.get(0)?,r.get(1)?)))?;
    }
    Ok(coverage)
}
