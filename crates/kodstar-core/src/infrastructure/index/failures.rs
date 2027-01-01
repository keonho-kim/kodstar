// Purpose: 실패 파일의 불완전한 사실 제거와 구조화된 입력 진단 저장.
// Pattern: Storage Adapter.
// Usage: analysis writer가 정상 세대와 같은 transaction에서 호출.
// Related: crates/kodstar-core/src/infrastructure/index/write.rs, crates/kodstar-core/src/application/analysis/pipeline/writer.rs.

use super::schema::diagnostics as table;
use super::write::FileRecord;
use crate::domain::diagnostics::{InputIssue, Result, SourceNote};
use crate::infrastructure::orm;
use diesel::prelude::*;
use rusqlite::Connection;

#[derive(Insertable)]
#[diesel(table_name=table,treat_none_as_default_value=false)]
struct Diagnostic<'a> {
    file_id: i64,
    code: &'a str,
    message: &'a str,
    line: Option<i64>,
}

pub(crate) fn report(
    c: &Connection,
    file_id: i64,
    code: &str,
    message: &str,
    line: Option<usize>,
) -> Result<()> {
    let line = line
        .map(i64::try_from)
        .transpose()
        .map_err(|_| crate::domain::diagnostics::Error::operation("diagnostic line overflow"))?;
    orm::execute(
        c,
        diesel::insert_into(table::table).values(Diagnostic {
            file_id,
            code,
            message,
            line,
        }),
    )?;
    Ok(())
}

pub(super) fn clear(c: &Connection, file: i64, codes: &[&str]) -> Result<()> {
    let rows = table::table
        .filter(table::file_id.eq(file))
        .filter(table::code.eq_any(codes));
    orm::execute(c, diesel::delete(rows))?;
    Ok(())
}

pub(crate) fn replace(
    connection: &super::cached::Sql<'_>,
    mut record: FileRecord,
    issue: InputIssue,
    message: &str,
) -> Result<()> {
    connection.execute(
        "INSERT OR IGNORE INTO seen_files VALUES(?1)",
        [crate::infrastructure::cache::paths::path_bytes(
            &record.path,
        )],
    )?;
    record.status = "skipped";
    let id = record.persist(connection)?;
    super::write::clear_file(connection, id)?;
    report(connection, id, issue.code, message, issue.line)
}

pub(crate) fn unavailable(connection: &Connection, file: i64) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM files WHERE id=?1 AND status='skipped')
        OR EXISTS(SELECT 1 FROM diagnostics WHERE file_id=?1 AND code IN ('source_syntax_partial','source_macro_incomplete','unexpanded_native_macros','source_external_macro'))",
        [file],
        |r| r.get(0),
    )?)
}

pub(crate) fn was_partial(
    connection: &super::cached::Sql<'_>,
    path: &std::path::Path,
) -> Result<bool> {
    Ok(connection.cached_row(
        "SELECT EXISTS(SELECT 1 FROM files_rows f JOIN diagnostics d ON d.file_id=f.id
         WHERE f.path=?1 AND d.code IN ('source_syntax_partial','source_macro_incomplete'))",
        [crate::infrastructure::cache::paths::path_bytes(path)],
        |r| r.get(0),
    )?)
}

pub(crate) fn partial(
    connection: &Connection,
    file: i64,
    span: Option<crate::domain::source::SourceSpan>,
    notes: &[SourceNote],
) -> Result<()> {
    let code = "source_syntax_partial";
    clear(connection, file, &[code])?;
    if let Some(span) = span {
        if let Some(hint) = notes.iter().find_map(|note| match note {
            SourceNote::Incomplete(c) => Some(c.guidance()),
            _ => None,
        }) {
            return report(connection, file, code, hint, Some(span.line));
        }
        report(
            connection,
            file,
            code,
            &format!(
                "Tree-sitter recovered source at {}:{}; uncertain scopes and providers retain candidate relationships",
                span.line, span.column
            ),
            Some(span.line),
        )?;
    }
    Ok(())
}

pub(crate) fn notes(connection: &Connection, file: i64, notes: &[SourceNote]) -> Result<()> {
    clear(
        connection,
        file,
        &["source_fragment_context", "source_syntax_recovered"],
    )?;
    for note in notes {
        let (code, message, line) = match *note {
            SourceNote::Incomplete(_) => continue,
            SourceNote::MacroFragment(line) => (
                "source_fragment_context",
                "Macro-provided syntax is a token fragment; complete expression semantics are unavailable",
                line,
            ),
            SourceNote::RecoveredDiscard(line) => (
                "source_syntax_recovered",
                "Unexpected ')' after discarded value. Parsed with a semicolon at the same byte, original source unchanged",
                line,
            ),
        };
        report(connection, file, code, message, Some(line))?;
    }
    Ok(())
}
