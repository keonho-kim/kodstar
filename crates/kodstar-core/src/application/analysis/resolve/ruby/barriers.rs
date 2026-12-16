// Purpose: 작업 내 불변인 Ruby 표식 유무와 후보 의존 소유자 검사를 분리.
// Pattern: Simple Module.
// Usage: ruby_members·ruby_dispatch가 같은 Prepared 수명에서 판정.
// Related: crates/kodstar-core/src/application/analysis/resolve/prepared.rs.

use crate::application::analysis::resolve::Lookup;
use crate::domain::diagnostics::Result;

#[derive(Clone, Copy)]
pub(in crate::application::analysis::resolve) enum Barriers {
    Absent,
    Scoped,
    Project,
}

impl Lookup<'_, '_> {
    pub(super) fn ruby_barred(&self) -> Result<bool> {
        let barriers = match self.prepared.ruby_barriers.get() {
            Some(barriers) => barriers,
            None => {
                let mode:i64=self.connection.cached_row("SELECT CASE
                    WHEN EXISTS(SELECT 1 FROM bindings_rows WHERE kind=(SELECT id FROM atoms WHERE value='ruby_project_barrier')) THEN 2
                    WHEN EXISTS(SELECT 1 FROM bindings_rows WHERE kind=(SELECT id FROM atoms WHERE value='ruby_lookup_barrier')) THEN 1
                    ELSE 0 END",[],|r|r.get(0))?;
                let barriers = match mode {
                    2 => Barriers::Project,
                    1 => Barriers::Scoped,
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
            Barriers::Scoped => Ok(self
                .connection
                .cached_row(BARRIERS, [self.fact], |r| r.get(0))?),
        }
    }
}

const BARRIERS: &str = r#"WITH RECURSIVE owners(id) AS (
    SELECT CASE WHEN s.kind_id IN (SELECT id FROM atoms WHERE value IN ('method','function')) THEN s.owner_id ELSE s.id END
    FROM resolution_candidates c CROSS JOIN symbols s ON s.id=c.id
    UNION
    SELECT r.target_id FROM owners o JOIN relationships r ON r.source_id=o.id JOIN facts f ON f.id=r.fact_id
    WHERE f.relation_id IN (SELECT id FROM atoms WHERE value IN ('inherits','mixes_in')) AND r.resolution='resolved'
), files(id) AS (
    SELECT s.file_id FROM owners o CROSS JOIN symbols s ON s.id=o.id
    UNION SELECT file_id FROM facts WHERE id=?1
), affected(id) AS (
    SELECT id FROM owners
    UNION
    SELECT s.id FROM files f CROSS JOIN symbols s ON s.file_id=f.id
    WHERE s.kind_id=(SELECT id FROM atoms WHERE value='file')
)
SELECT EXISTS(
    SELECT 1 FROM affected a CROSS JOIN symbols s ON s.id=a.id
    JOIN bindings b ON b.file_id=s.file_id AND b.target_local=s.local_id
    WHERE b.kind_id=(SELECT id FROM atoms WHERE value='ruby_lookup_barrier')
);"#;
