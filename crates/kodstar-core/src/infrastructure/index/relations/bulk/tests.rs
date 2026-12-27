// Purpose: 전체 관계 공개의 메모리·중도 이관·SQL 경로가 동일한 ID와 근거를 보존하는지 검증.
// Pattern: Differential Integration Test.
// Usage: relations::bulk 테스트가 실제 SQLite 트랜잭션과 압축 관계 저장소를 사용.
// Related: crates/kodstar-core/src/infrastructure/index/relations/bulk.rs, crates/kodstar-core/src/infrastructure/index/relations/publication.rs.

use super::{Buffer, Edge};
use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use crate::infrastructure::index::{packed, relations};
use rusqlite::{Connection, types::Value};

#[derive(Clone, Copy)]
enum Phase {
    Ordinary,
    Bases,
    ResumeDuringBases,
    ResumeAfterBases,
}

fn publish(limit: usize, phase: Phase) -> Result<Vec<Vec<Value>>> {
    let mut db = Connection::open_in_memory()?;
    relations::tests::parents(&db)?;
    packed::register(&db)?;
    db.execute_batch(relations::SCHEMA)?;
    db.execute_batch(
        "PRAGMA foreign_keys=ON;
         INSERT INTO files_rows VALUES(1),(2);
         INSERT INTO symbols_rows VALUES(1),(2),(3);
         INSERT INTO facts_rows VALUES(1,1),(2,2),(3,1),(4,1);
         INSERT INTO relationships VALUES(1,1,1,2,NULL,'resolved','base',NULL);
         CREATE TEMP TABLE resolution_relationships(id INTEGER PRIMARY KEY,
          fact_id INTEGER,source_id INTEGER,target_id INTEGER,external_key TEXT,
          resolution TEXT,rule TEXT,reason TEXT);",
    )?;
    let tx = db.transaction()?;
    let mut buffer = Buffer::new(limit, &Cancellation::default());
    buffer.push(
        &tx,
        Edge {
            file: 2,
            fact: 2,
            source: 3,
            target: None,
            external: None,
            state: "unresolved",
            rule: "lexical",
            reason: Some("unknown"),
        },
    )?;
    match phase {
        Phase::Ordinary => (),
        Phase::Bases | Phase::ResumeAfterBases => buffer.finish_bases(),
        Phase::ResumeDuringBases => {
            buffer.resume_sql(&tx)?;
            buffer = Buffer::new(0, &Cancellation::default());
        }
    }
    for target in [Some(3), Some(2), None] {
        buffer.push(
            &tx,
            Edge {
                file: 1,
                fact: 3,
                source: 1,
                target,
                external: target.is_none().then(|| "x".repeat(32 * 1024)),
                state: "ambiguous",
                rule: "binding",
                reason: Some("multiple targets"),
            },
        )?;
    }
    buffer.push(
        &tx,
        Edge {
            file: 1,
            fact: 4,
            source: 1,
            target: Some(2),
            external: None,
            state: "candidate",
            rule: "base",
            reason: Some("unchecked"),
        },
    )?;
    if matches!(phase, Phase::ResumeAfterBases) {
        buffer.resume_sql(&tx)?;
    } else {
        buffer.publish(&tx)?;
    }
    relations::publish(&tx, true)?;
    tx.commit()?;
    relations::verify(&db)?;
    let mut query = db.prepare(
        "SELECT r.id,r.fact_id,r.source_id,r.target_id,r.external_key,r.resolution,
         r.rule_id,t.value,r.reason_id,u.value FROM relationship_rows r
         JOIN relation_texts t ON t.id=r.rule_id LEFT JOIN relation_texts u ON u.id=r.reason_id
         ORDER BY r.id",
    )?;
    let rows = query.query_map([], |r| (0..10).map(|i| r.get(i)).collect())?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[test]
fn spill_in_a_multi_target_fact_preserves_prior_ids_order_and_evidence() -> Result<()> {
    let staged = publish(0, Phase::Ordinary)?;
    assert_eq!(staged.len(), 6);
    assert_eq!(publish(16 * 1024, Phase::Ordinary)?, staged);
    assert_eq!(publish(128 * 1024, Phase::Ordinary)?, staged);
    Ok(())
}

#[test]
fn base_ids_and_labels_precede_ordinary_results_even_after_a_spill() -> Result<()> {
    let staged = publish(0, Phase::Bases)?;
    assert_eq!(staged.len(), 6);
    // A file-2 base must precede the file-1 input, even when its rule sorts later.
    assert_eq!(staged[1][1], Value::Integer(2));
    assert_eq!(staged[1][6], Value::Integer(2));
    assert_eq!(staged[1][8], Value::Integer(3));
    for phase in [
        Phase::Bases,
        Phase::ResumeDuringBases,
        Phase::ResumeAfterBases,
    ] {
        for limit in [16 * 1024, 128 * 1024] {
            assert_eq!(publish(limit, phase)?, staged);
        }
    }
    Ok(())
}
