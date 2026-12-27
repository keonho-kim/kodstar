// Purpose: 역조회 페이지 경계·64비트 ID·FK 삭제·손상 검증.
// Pattern: Storage Regression Test.
// Usage: core 단위 검사가 codec과 실제 관계 cursor를 검증.
// Related: crates/kodstar-core/src/infrastructure/index/relations/routing/mod.rs, crates/kodstar-core/src/infrastructure/index/relations/verification.rs.

use super::*;
use crate::domain::relations::Resolution;
use rusqlite::types::Value;

#[test]
fn pages_cover_boundary_and_large_block_ids_without_losing_cascades() -> Result<()> {
    let c = Connection::open_in_memory()?;
    super::super::tests::parents(&c)?;
    crate::infrastructure::index::packed::register(&c)?;
    c.execute_batch(super::super::SCHEMA)?;
    c.execute_batch(
        "PRAGMA foreign_keys=ON; INSERT INTO files_rows VALUES(1);
        INSERT INTO symbols_rows VALUES(1),(2); INSERT INTO facts_rows VALUES(1,1);
        INSERT INTO relation_texts VALUES(1,'fixture');",
    )?;
    let blocks = [1, 1024, 1025, 2048, i64::MAX];
    let mut writer = super::super::Writer::new(&c)?;
    for (n, block) in blocks.into_iter().enumerate() {
        writer.store(
            block,
            1,
            1,
            &[Relation {
                id: n as i64 + 1,
                fact: 1,
                source: 1,
                target: Some(2),
                external: None,
                state: Resolution::Resolved,
                rule: 1,
                reason: None,
            }],
        )?;
    }
    let mut cursor = Cursor::default();
    let mut after = 0;
    for expected in blocks {
        assert_eq!(
            cursor.next(&c, 3, &Value::Integer(2), after)?,
            Some(expected)
        );
        after = expected;
    }
    assert_eq!(cursor.next(&c, 3, &Value::Integer(2), after)?, None);
    super::super::verify(&c).map_err(|e| rusqlite::Error::UserFunctionError(Box::new(e)))?;
    c.execute_batch("BEGIN; UPDATE relation_route_pages SET payload=X'00';")?;
    assert!(super::super::verify(&c).is_err());
    c.execute_batch("ROLLBACK;")?;
    let mut live = Cursor::default();
    assert_eq!(live.next(&c, 3, &Value::Integer(2), 0)?, Some(1));
    c.execute("DELETE FROM facts_rows WHERE id=1", [])?;
    assert_eq!(live.next(&c, 3, &Value::Integer(2), 1)?, None);
    assert_eq!(
        c.query_row("SELECT count(*) FROM relation_route_pages", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    Ok(())
}

#[test]
fn page_edits_are_idempotent_and_reject_malformed_or_unbounded_slots() -> Result<()> {
    let bytes = codec::change(&[], 0, true)?;
    assert_eq!(codec::change(&bytes, 0, true)?, bytes);
    let bytes = codec::change(&bytes, 1023, true)?;
    assert_eq!(codec::decode(&bytes)?, vec![0, 1023]);
    assert_eq!(codec::change(&bytes, 500, false)?, bytes);
    assert!(codec::change(&bytes, 1024, true).is_err());
    for malformed in [&[0][..], &[128, 0][..], &[129, 8][..]] {
        assert!(codec::decode(malformed).is_err());
    }
    assert!(codec::absolute(i64::MAX, 0).is_err());
    Ok(())
}

#[test]
fn updating_and_deleting_a_block_preserves_other_routes() -> Result<()> {
    let c = Connection::open_in_memory()?;
    super::super::tests::parents(&c)?;
    crate::infrastructure::index::packed::register(&c)?;
    c.execute_batch(super::super::SCHEMA)?;
    c.execute_batch(
        "PRAGMA foreign_keys=ON; INSERT INTO files_rows VALUES(1);
        INSERT INTO symbols_rows VALUES(1),(2); INSERT INTO relation_texts VALUES(1,'fixture');
        WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<257)
        INSERT INTO facts_rows SELECT n,1 FROM ids;",
    )?;
    let row = |id| Relation {
        id,
        fact: id,
        source: 1,
        target: Some(2),
        external: None,
        state: Resolution::Resolved,
        rule: 1,
        reason: None,
    };
    let mut writer = super::super::Writer::new(&c)?;
    for id in 1..=256 {
        writer.store(id, 1, 1, &[row(id)])?;
    }
    let rows = [row(1), row(257)];
    let mut sets = super::super::sets::Writer::new(&c)?;
    let payload = super::super::codec::encode(&rows, &mut sets)?;
    let routes = super::encode(&rows)?;
    let mut update =
        c.prepare("UPDATE relation_blocks SET count=2,payload=?1,routes=?2 WHERE id=1")?;
    update.execute(rusqlite::params![payload, routes])?;
    let mut delete = c.prepare("DELETE FROM relation_blocks WHERE id=1")?;
    c.execute("INSERT INTO relation_id_ranges VALUES(257,257,1)", [])?;
    super::super::verify(&c).map_err(|e| rusqlite::Error::UserFunctionError(Box::new(e)))?;
    delete.execute([])?;
    let surviving: i64 = c.query_row("SELECT count(*) FROM relationships", [], |r| r.get(0))?;
    assert_eq!(surviving, 255);
    super::super::verify(&c).map_err(|e| rusqlite::Error::UserFunctionError(Box::new(e)))?;
    Ok(())
}

const BLOCKS: i64 = 1031;

fn empty_graph() -> Result<Connection> {
    let c = Connection::open_in_memory()?;
    super::super::tests::parents(&c)?;
    crate::infrastructure::index::packed::register(&c)?;
    c.execute_batch(super::super::SCHEMA)?;
    c.execute_batch(
        "PRAGMA foreign_keys=ON;
         INSERT INTO files_rows VALUES(1);
         INSERT INTO symbols_rows VALUES(1),(2);
         INSERT INTO relation_texts VALUES(1,'fixture'),(2,'reason');",
    )?;
    c.execute(
        "WITH RECURSIVE seq(id) AS (VALUES(1) UNION ALL SELECT id+1 FROM seq WHERE id<?1)
         INSERT INTO facts_rows SELECT id,1 FROM seq",
        [BLOCKS],
    )?;
    Ok(c)
}

fn write_blocks(c: &Connection, first: i64, last: i64) -> Result<()> {
    let mut writer = super::super::Writer::new(c)?;
    for id in first..=last {
        let row = Relation {
            id,
            fact: id,
            source: 1,
            target: Some(if id % 17 == 0 { 1 } else { 2 }),
            external: None,
            state: Resolution::Candidate,
            rule: 1,
            reason: Some(2),
        };
        writer.store(id, 1, 1, &[row])?;
    }
    Ok(())
}

fn pages(c: &Connection) -> Result<Vec<Vec<Value>>> {
    let mut query = c.prepare_cached(
        "SELECT kind,entity,page,payload FROM relation_route_pages ORDER BY kind,entity,page",
    )?;
    query
        .query_map([], |r| (0..4).map(|i| r.get(i)).collect())?
        .collect()
}

#[test]
fn initial_pages_match_trigger_bytes_and_later_inserts_keep_routing()
-> crate::domain::diagnostics::Result<()> {
    let mut c = empty_graph()?;
    let tx = c.transaction()?;
    write_blocks(&tx, 1, BLOCKS)?;
    let expected = pages(&tx)?;
    tx.rollback()?;

    let tx = c.transaction()?;
    let batch =
        initial::Pages::begin(&tx, BLOCKS as usize, 1 << 20)?.ok_or_else(packed::invalid)?;
    write_blocks(&tx, 1, BLOCKS - 1)?;
    batch.finish(&tx, &crate::Cancellation::default())?;
    write_blocks(&tx, BLOCKS, BLOCKS)?;
    tx.commit()?;
    assert_eq!(pages(&c)?, expected);
    super::super::verify(&c)
}

#[test]
fn failed_or_cancelled_page_creation_restores_trigger_on_rollback()
-> crate::domain::diagnostics::Result<()> {
    for cancelled in [false, true] {
        let mut c = empty_graph()?;
        let tx = c.transaction()?;
        let batch =
            initial::Pages::begin(&tx, BLOCKS as usize, 1 << 20)?.ok_or_else(packed::invalid)?;
        write_blocks(&tx, 1, 2)?;
        let cancel = crate::Cancellation::default();
        if cancelled {
            cancel.cancel();
        } else {
            tx.execute_batch(
                "CREATE TEMP TRIGGER fail_page BEFORE INSERT ON main.relation_route_pages
                 WHEN NEW.kind=6 BEGIN SELECT RAISE(ABORT,'stop page publication'); END;",
            )?;
        }
        let error = batch
            .finish(&tx, &cancel)
            .expect_err("page creation must fail");
        assert_eq!(error.kind == crate::ErrorKind::Cancelled, cancelled);
        tx.rollback()?;
        write_blocks(&c, 1, 1)?;
        super::super::verify(&c)?;
    }
    Ok(())
}

#[test]
fn repeated_target_sets_count_once_per_block_and_missing_sets_abort_publication()
-> crate::domain::diagnostics::Result<()> {
    let mut c = empty_graph()?;
    let shared = |id| Relation {
        id,
        fact: id,
        source: 1,
        target: None,
        external: Some("module::".repeat(9)),
        state: Resolution::Resolved,
        rule: 1,
        reason: None,
    };
    let cancel = crate::Cancellation::default();
    let tx = c.transaction()?;
    let batch =
        initial::Pages::begin(&tx, BLOCKS as usize, 1 << 20)?.ok_or_else(packed::invalid)?;
    super::super::Writer::new(&tx)?.store(1, 1, 1, &[shared(1), shared(2)])?;
    tx.execute("DELETE FROM relation_sets", [])?;
    assert!(batch.finish(&tx, &cancel).is_err());
    tx.rollback()?;

    let tx = c.transaction()?;
    let batch =
        initial::Pages::begin(&tx, BLOCKS as usize, 1 << 20)?.ok_or_else(packed::invalid)?;
    let mut writer = super::super::Writer::new(&tx)?;
    for block in 1..=512 {
        writer.store(block, 1, 1, &[shared(2 * block - 1), shared(2 * block)])?;
    }
    drop(writer);
    batch.finish(&tx, &cancel)?;
    super::super::Writer::new(&tx)?.store(513, 1, 1, &[shared(1025)])?;
    tx.commit()?;
    let refs: i64 = c.query_row("SELECT refs FROM relation_sets", [], |r| r.get(0))?;
    assert_eq!(refs, 513);
    super::super::verify(&c)
}

#[test]
fn batch_does_not_replace_a_custom_insert_guard() -> crate::domain::diagnostics::Result<()> {
    let mut c = empty_graph()?;
    c.execute_batch(
        "DROP TRIGGER relation_sets_insert_guard;
         CREATE TRIGGER relation_sets_insert_guard BEFORE INSERT ON relation_blocks
         BEGIN SELECT RAISE(ABORT, 'blocked insert'); END;",
    )?;
    let tx = c.transaction()?;
    assert!(initial::Pages::begin(&tx, BLOCKS as usize, 1 << 20)?.is_none());
    assert!(write_blocks(&tx, 1, 1).is_err());
    tx.rollback()?;
    Ok(())
}
