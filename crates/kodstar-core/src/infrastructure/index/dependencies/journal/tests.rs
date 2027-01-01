// Purpose: 조회 근거의 중복·대형 키·배치 경계와 실패 시 원자성을 확인한다.
// Pattern: Unit Test.
// Usage: dependencies::journal 테스트에서 실행한다.
// Related: crates/kodstar-core/src/infrastructure/index/dependencies/journal.rs, crates/kodstar-core/src/infrastructure/index/dependencies/runs.rs.

use super::*;

#[test]
fn a_short_batch_does_not_replay_previous_slots() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(
        "CREATE TABLE resolution_dependencies(fact_id,kind,lookup_key,found,
            PRIMARY KEY(fact_id,kind,lookup_key)) WITHOUT ROWID;",
    )?;
    let mut journal = Journal::new(&c, 1024 * 1024);
    for fact in 1..=32 {
        journal.record(1, fact, "scope:type", "Item", false)?;
    }
    journal.flush()?;
    c.execute("DELETE FROM resolution_dependencies", [])?;
    journal.record(1, 33, "module_provider", "crate::api", true)?;
    journal.flush()?;
    assert_eq!(
        c.query_row("SELECT count(*) FROM resolution_dependencies", [], |r| r
            .get::<_, i64>(0))?,
        1
    );
    Ok(())
}

#[test]
fn final_dependencies_preserve_replacement_order_and_rollback() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch("CREATE TABLE resolution_dependencies(fact_id INTEGER CHECK(fact_id>0),kind TEXT,lookup_key TEXT,found INTEGER,PRIMARY KEY(fact_id,kind,lookup_key));BEGIN;")?;
    let mut journal = Journal::new(&c, 1024 * 1024);
    journal.record(1, 1, "expression", "key", true)?;
    journal.record(1, 2, "expression", "missing", false)?;
    journal.record(1, 1, "expression", "key", false)?;
    journal.record(1, 1, "scope:value", "key", true)?;
    journal.flush()?;
    let found:bool=c.query_row("SELECT found FROM resolution_dependencies WHERE fact_id=1 AND kind='scope:value' AND lookup_key='key'",[],|r|r.get(0))?;
    assert!(found);
    let count: i64 = c.query_row(
        "SELECT count(*) FROM resolution_dependencies WHERE found=0",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(count, 2);
    journal.record(1, 3, "expression", "valid", true)?;
    journal.record(1, -1, "expression", "invalid", true)?;
    assert!(journal.flush().is_err());
    assert_eq!(
        c.query_row("SELECT count(*) FROM resolution_dependencies", [], |r| r
            .get::<_, i64>(0))?,
        3
    );
    c.execute_batch("ROLLBACK")?;
    assert_eq!(
        c.query_row("SELECT count(*) FROM resolution_dependencies", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    Ok(())
}

#[test]
fn oversized_evidence_preserves_prior_misses_and_later_replacements() -> Result<()> {
    let c = Connection::open_in_memory()?;
    c.execute_batch(
        "BEGIN;
            CREATE TABLE resolution_dependencies(fact_id,kind,lookup_key,found,
               PRIMARY KEY(fact_id,kind,lookup_key)) WITHOUT ROWID;
            CREATE TABLE dictionary_blocks(id);
            CREATE TABLE dictionary_routes(id);
            CREATE TABLE lookup_pages(id);
            CREATE TABLE atoms(id,value);
            CREATE TABLE facts_rows(language);",
    )?;
    let mut journal = Journal::new(&c, 1 << 20);
    journal.initial = Initial::new(&c, 1 << 20, &crate::Cancellation::default())?;
    journal.record(1, 1, "scope", "a", false)?;
    journal.record(1, 1, "scope", "b", true)?;
    journal.record(1, 1, "scope", &"x".repeat(65536), true)?;
    journal.record(1, 1, "scope", "b", false)?;
    journal.flush()?;
    let summary = c.query_row(
        "SELECT count(*), sum(found),max(length(lookup_key)) FROM resolution_dependencies",
        [],
        |r| {
            Ok((
                r.get::<_, u32>(0)?,
                r.get::<_, u32>(1)?,
                r.get::<_, u32>(2)?,
            ))
        },
    )?;
    assert_eq!(summary, (3, 1, 65536));
    Ok(())
}

#[test]
fn dependencies_survive_rollover_and_an_oversized_last_write() -> Result<()> {
    use crate::infrastructure::index::fixed::Budget;
    let c = Connection::open_in_memory()?;
    c.set_limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH, 8 << 20)?;
    c.execute_batch(
        "BEGIN;
         CREATE TABLE resolution_dependencies(fact_id,kind,lookup_key,found,
             PRIMARY KEY(fact_id,kind,lookup_key)) WITHOUT ROWID;
         CREATE TABLE dictionary_blocks(id);
         CREATE TABLE dictionary_routes(id);
         CREATE TABLE lookup_pages(id);
         CREATE TABLE atoms(id,value);
         CREATE TABLE facts_rows(language);",
    )?;
    let budget = Budget::new(&c, "lookup budget")?;
    budget.reserve((4 << 20) + (512 << 10))?;
    let mut journal = Journal::new(&c, budget.limit);
    journal.buffer_initial(&budget, &crate::Cancellation::default())?;
    // The same lookup crosses a full batch, a later batch and SQL replay.
    let key = "a".repeat(4096);
    for fact in 1..=640 {
        journal.record(1, fact, "scope", &key, true)?;
    }
    journal.record(1, 1, "scope", &key, false)?;
    journal.record(1, 2, "scope", &"x".repeat(65536), false)?;
    journal.prepare_read()?;
    let saved = c.query_row(
        "SELECT count(*), sum(found),max(length(lookup_key)) FROM resolution_dependencies",
        [],
        |r| {
            Ok((
                r.get::<_, usize>(0)?,
                r.get::<_, usize>(1)?,
                r.get::<_, usize>(2)?,
            ))
        },
    )?;
    assert_eq!(saved, (641, 639, 65536));
    Ok(())
}
