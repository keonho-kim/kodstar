// Purpose: 부분 구문 입력과 provider의 관계가 확정 결과로 공개되지 않게 제한.
// Pattern: Evidence Guard.
// Usage: resolver 준비와 관계 공개가 현재 세대의 복구 입력 집합을 조회.
// Related: crates/kodstar-core/src/application/analysis/resolve/publication.rs, crates/kodstar-core/src/infrastructure/index/failures.rs.

use super::{FileContext, Lookup, budget::Budget, sets::Keys};
use crate::{domain::diagnostics::Result, infrastructure::index::cached::Sql};
use rusqlite::OptionalExtension;
use std::sync::Arc;

#[derive(Clone, Default)]
pub(super) enum Quality {
    #[default]
    Clean,
    Indexed(Arc<Partial>),
    Sql,
}
pub(super) struct Partial {
    files: Keys,
    symbols: Keys,
}

impl Quality {
    pub(super) fn may_be_partial(&self, file: i64) -> bool {
        match self {
            Self::Clean => false,
            Self::Indexed(index) => index.files.contains(file),
            Self::Sql => true,
        }
    }

    pub(super) fn partial(&self) -> bool {
        !matches!(self, Self::Clean)
    }
    pub(super) fn load(c: &Sql<'_>, budget: &mut Budget<'_>) -> Result<Self> {
        if !prepare(c)? {
            return Ok(Self::Clean);
        }
        let Some(files) = Keys::load(c, budget, "SELECT id FROM syntax_partial_files")? else {
            return Ok(Self::Sql);
        };
        let Some(symbols) = Keys::load(c, budget, "SELECT id FROM syntax_partial_symbols")? else {
            return Ok(Self::Sql);
        };
        Ok(Self::Indexed(Arc::new(Partial { files, symbols })))
    }
}

pub(super) fn prepare(c: &Sql<'_>) -> Result<bool> {
    c.execute_batch("CREATE TEMP TABLE IF NOT EXISTS syntax_partial_files(id INTEGER PRIMARY KEY);
        DELETE FROM syntax_partial_files;
        INSERT OR IGNORE INTO syntax_partial_files SELECT file_id FROM diagnostics WHERE code IN ('source_syntax_partial','source_macro_incomplete');
        CREATE TEMP TABLE IF NOT EXISTS syntax_partial_symbols(id INTEGER PRIMARY KEY);
        DELETE FROM syntax_partial_symbols;
        WITH RECURSIVE damaged(file,first,last) AS MATERIALIZED (
            SELECT b.file_id,b.start_byte,b.end_byte FROM syntax_partial_files f
            CROSS JOIN bindings_rows b ON b.file_id=f.id
            WHERE b.kind=(SELECT id FROM atoms WHERE value='damaged_body')
            AND NOT EXISTS(SELECT 1 FROM diagnostics d WHERE d.file_id=f.id AND d.code='source_macro_incomplete')
        ), tainted(id) AS (
            SELECT s.id FROM syntax_partial_files f CROSS JOIN symbols_rows s ON f.id=s.file_id
            WHERE NOT EXISTS(SELECT 1 FROM damaged WHERE file=f.id)
              OR EXISTS(SELECT 1 FROM damaged WHERE file=f.id AND first<=s.start_byte AND last>=s.end_byte)
            UNION SELECT a.canonical_id FROM symbol_aliases a JOIN tainted t ON t.id=a.symbol_id
            UNION SELECT a.symbol_id FROM symbol_aliases a JOIN tainted t ON t.id=a.canonical_id
            UNION SELECT s.id FROM symbols s JOIN tainted t ON t.id=s.owner_id)
        INSERT OR IGNORE INTO syntax_partial_symbols SELECT id FROM tainted;")?;
    Ok(c.cached_row(
        "SELECT EXISTS(SELECT 1 FROM syntax_partial_files)",
        [],
        |r| r.get(0),
    )?)
}

impl Lookup<'_, '_> {
    pub(super) fn recovered_source_candidates(
        &mut self,
        context: &FileContext,
        source: i64,
        count: i64,
        first: Option<i64>,
    ) -> Result<()> {
        let uncertain: bool = match &self.prepared.quality {
            Quality::Clean => return Ok(()),
            Quality::Indexed(data) if data.symbols.contains(source) => true,
            Quality::Indexed(data) if count <= 1 => {
                first.is_some_and(|id| data.symbols.contains(id))
            }
            Quality::Indexed(data) => {
                let mut q = self
                    .connection
                    .cached_prepare("SELECT id FROM resolution_candidates")?;
                let mut rows = q.query([])?;
                let mut found = false;
                while let Some(row) = rows.next()? {
                    if data.symbols.contains(row.get(0)?) {
                        found = true;
                        break;
                    }
                }
                found
            }
            Quality::Sql => self.connection.cached_row(
                "SELECT EXISTS(SELECT 1 FROM syntax_partial_symbols WHERE id=?1)
                 OR EXISTS(SELECT 1 FROM resolution_candidates c
                    CROSS JOIN syntax_partial_symbols s ON s.id=c.id)",
                [source],
                |r| r.get(0),
            )?,
        };
        if uncertain
            && count == 1
            && self.rule == "native_macro_definition"
            && let Some(id) = first
            && self.prepared.native_macros
            && let Some(guarded) = self
                .connection
                .cached_row(
                    "SELECT guarded FROM macro_aliases WHERE id=?1 AND file=?2 AND until_site IS NULL",
                    rusqlite::params![id, context.id],
                    |r| r.get::<_, bool>(0),
                )
                .optional()?
        {
            if guarded {
                self.rule = "guarded_macro_alias";
                self.reason = Some("unique local macro alias under a matching include guard");
                self.candidate_only = false;
            }
            return Ok(());
        }
        if uncertain {
            self.candidate_only = true;
            self.reason = Some("source syntax recovery leaves binding or provider scope uncertain");
        }
        Ok(())
    }
}
