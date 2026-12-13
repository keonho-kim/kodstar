// Purpose: 이웃 조회가 무관한 전체 정점·파일 view를 복원하지 않는지 검증.
// Pattern: Query Plan Regression Test.
// Usage: traversal 테스트가 1,600개 정점에서 실제 SQL의 scan 수를 확인.
// Related: crates/kodstar-core/src/infrastructure/index/adjacency.rs, crates/kodstar-core/src/application/query/traversal/disk.rs.

use super::*;
use crate::application::query::traversal::graph::Orientation;
use rusqlite::StatementStatus;

#[test]
fn neighbor_lookup_does_not_materialize_all_symbol_rows() -> Result<()> {
    let c = fixture(1600)?;
    for (direction, id) in [(Orientation::Out, 2), (Orientation::In, 4)] {
        let query = disk::neighbors_query(direction);
        let mut statement = c.prepare(&query)?;
        let mut rows = statement.query([id])?;
        let mut count = 0;
        while rows.next()?.is_some() {
            count += 1;
        }
        drop(rows);
        assert!(count > 0);
        assert!(
            statement.get_status(StatementStatus::FullscanStep) < 20,
            "a neighbor lookup must not rescan all 1,600 unrelated symbol rows"
        );
    }
    Ok(())
}

#[test]
fn repeated_block_and_reverse_route_reads_reuse_the_prepared_plan() -> Result<()> {
    let temp = tempfile::tempdir().map_err(|e| Error::caused_by("create index fixture", e))?;
    let path = temp.path().join("index.sqlite");
    for writable in [true, false] {
        let db = crate::infrastructure::index::open(&path, temp.path(), writable, 8 << 20)?;
        for query in [
            "SELECT id FROM relation_blocks WHERE source_id=?1 AND id>?2 ORDER BY id LIMIT 1",
            "SELECT page,payload FROM relation_route_pages WHERE kind=?1 AND entity=?2 AND page>=?3 ORDER BY page LIMIT 1",
        ] {
            let mut statement = db.prepare(query)?;
            for id in 1..=32 {
                let args = [id, id, 0];
                let count = statement.parameter_count();
                assert!(
                    statement
                        .query(rusqlite::params_from_iter(&args[..count]))?
                        .next()?
                        .is_none()
                );
                statement.clear_bindings();
            }
            assert_eq!(
                statement.get_status(StatementStatus::RePrepare),
                0,
                "{query}"
            );
        }
    }
    Ok(())
}
