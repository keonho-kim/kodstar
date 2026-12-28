// Purpose: 작업 내 불변인 Ruby 표식 유무와 후보 의존 소유자 검사를 분리.
// Pattern: Simple Module.
// Usage: ruby_members·ruby_dispatch가 같은 Prepared 수명에서 판정.
// Related: crates/kodstar-core/src/application/analysis/resolve/prepared.rs.

use crate::application::analysis::resolve::Lookup;
use crate::domain::diagnostics::Result;
use std::sync::LazyLock;

#[derive(Clone, Copy)]
pub(in crate::application::analysis::resolve) enum Barriers {
    Absent,
    Scoped,
    Project,
}

impl Lookup<'_, '_> {
    pub(super) fn ruby_barred(&self) -> Result<bool> {
        static INDEXED: LazyLock<String> =
            LazyLock::new(|| super::super::members::indexed_bases(BARRIERS));
        let barriers = match self.prepared.ruby_barriers.get() {
            Some(barriers) => barriers,
            None => {
                let mode:i64=self.connection.cached_row("SELECT CASE
                    WHEN EXISTS(SELECT 1 FROM bindings_rows WHERE kind=(SELECT id FROM atoms WHERE value='ruby_project_barrier')) THEN 2
                    WHEN EXISTS(SELECT 1 FROM bindings_rows WHERE kind=(SELECT id FROM atoms WHERE value='ruby_lookup_barrier')) THEN 1
                    ELSE 0 END",[],|r|r.get(0))?;
                let barriers = match mode {
                    2 => Barriers::Project,
                    1 => {
                        // A file-level marker affects any of its candidate owners.
                        // Restrict lookup to marked files, not all symbols in each file.
                        self.connection.execute_batch(SCOPED)?;
                        Barriers::Scoped
                    }
                    _ => Barriers::Absent,
                };
                // Raw barrier kinds do not change during preparation or resolution.
                // Prepared is discarded before the next update, including negative results.
                self.prepared.ruby_barriers.set(Some(barriers));
                barriers
            }
        };
        match barriers {
            Barriers::Absent => Ok(false),
            Barriers::Project => Ok(true),
            Barriers::Scoped => {
                let query = if self.prepared.member_bases {
                    INDEXED.as_str()
                } else {
                    BARRIERS
                };
                Ok(self
                    .connection
                    .cached_row(query, [self.fact], |r| r.get(0))?)
            }
        }
    }
}

const SCOPED: &str = r#"CREATE TEMP TABLE IF NOT EXISTS ruby_barriers(
    id INTEGER PRIMARY KEY,file INTEGER);
CREATE INDEX IF NOT EXISTS temp.ruby_barriers_file ON ruby_barriers(file);
DELETE FROM ruby_barriers;
INSERT OR IGNORE INTO ruby_barriers
    SELECT s.id,CASE WHEN s.kind_value=(SELECT id FROM atoms WHERE value='file') THEN s.file_id END
    FROM bindings_rows b CROSS JOIN symbols_rows s
      ON s.file_id=b.file_id AND s.local_id=b.target_local
    WHERE b.kind=(SELECT id FROM atoms WHERE value='ruby_lookup_barrier');"#;

const BARRIERS: &str = r#"WITH RECURSIVE owners(id) AS (
    SELECT CASE WHEN s.kind_value IN (SELECT id FROM atoms WHERE value IN ('method','function')) THEN s.owner_id ELSE s.id END
    FROM resolution_candidates c CROSS JOIN symbols_rows s ON s.id=c.id
    UNION
    SELECT r.target_id FROM owners o CROSS JOIN relationship_rows r ON r.source_id=o.id
    CROSS JOIN facts_rows f ON f.id=r.fact_id
    WHERE f.relation IN (SELECT id FROM atoms WHERE value IN ('inherits','mixes_in')) AND r.resolution='resolved'
), files(id) AS (
    SELECT s.file_id FROM owners o CROSS JOIN symbols_rows s ON s.id=o.id
    UNION SELECT file_id FROM facts_rows WHERE id=?1
)
SELECT EXISTS(SELECT 1 FROM owners o CROSS JOIN ruby_barriers b ON b.id=o.id)
    OR EXISTS(SELECT 1 FROM files f CROSS JOIN ruby_barriers b ON b.file=f.id)"#;
