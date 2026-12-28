// Purpose: 압축 의존성의 한도·손상 거부와 부분 파일 공개의 보존 검증.
// Pattern: Unit Test.
// Usage: index dependency adapter의 의미·SQL 경계 회귀 검사.
// Related: crates/kodstar-core/src/infrastructure/index/dependencies/mod.rs.

use super::*;

#[test]
fn gaps_preserve_maximum_ids_and_found_bits() -> Result<()> {
    let mut bytes = Vec::new();
    codec::push(&mut bytes, 1, 0, false)?;
    codec::push(&mut bytes, 3, 1, true)?;
    codec::push(&mut bytes, i64::MAX, 3, false)?;
    assert_eq!(
        codec::json(&bytes, 3)?,
        format!("[[1,0],[3,1],[{},0]]", i64::MAX)
    );
    assert!(bytes.len() < 16);
    Ok(())
}

#[test]
fn malformed_or_unbounded_blocks_are_rejected() {
    for (bytes, count) in [
        (vec![], 0),
        (vec![], 1),
        (vec![0], 1),
        (vec![2, 2], 1),
        (vec![0x82, 0], 1),
        (vec![255; 11], 1),
        (vec![2; 129], 129),
    ] {
        assert!(codec::json(&bytes, count).is_err(), "{bytes:?}");
    }
}

#[test]
fn bounded_publication_preserves_both_lookup_outcomes_and_deletion() -> Result<()> {
    let connection = Connection::open_in_memory()?;
    register(&connection)?;
    super::super::packed::register(&connection)?;
    connection.execute_batch(super::super::dictionary::SCHEMA)?;
    connection.execute_batch("PRAGMA trusted_schema=OFF;
        CREATE TABLE files_rows(id INTEGER PRIMARY KEY); CREATE TABLE facts(id INTEGER PRIMARY KEY,file_id INTEGER);

        CREATE TEMP TABLE resolution_dependencies(fact_id INTEGER,kind TEXT,lookup_key TEXT,found INTEGER);
        INSERT INTO files_rows VALUES(1),(2);
        WITH RECURSIVE ids(id) AS (VALUES(1) UNION ALL SELECT id+1 FROM ids WHERE id<300)
        INSERT INTO facts SELECT id,CASE WHEN id<290 THEN 1 ELSE 2 END FROM ids;
        INSERT INTO resolution_dependencies SELECT id,'name','target',id%2 FROM facts;")?;
    connection.execute_batch(crate::infrastructure::index::dependencies::SCHEMA)?;
    publication::publish(&connection, None)?;
    assert_eq!(
        connection.query_row("SELECT count(*) FROM lookup_blocks", [], |r| r
            .get::<_, i64>(0))?,
        4
    );
    let sql = "SELECT count(*) FROM lookup_blocks b,kodstar_posting_rows(b.payload,b.count)";
    assert_eq!(connection.query_row(sql, [], |r| r.get::<_, i64>(0))?, 300);
    connection.execute_batch("CREATE TEMP TABLE writes(value INTEGER);
        CREATE TEMP TRIGGER observe_insert AFTER INSERT ON main.lookup_pages BEGIN INSERT INTO writes VALUES(1); END;
        CREATE TEMP TRIGGER observe_update AFTER UPDATE ON main.lookup_pages BEGIN INSERT INTO writes VALUES(1); END;
        CREATE TEMP TRIGGER observe_delete AFTER DELETE ON main.lookup_pages BEGIN INSERT INTO writes VALUES(1); END;")?;
    publication::publish(&connection, None)?;
    assert_eq!(
        connection.query_row("SELECT count(*) FROM writes", [], |r| r.get::<_, i64>(0))?,
        0,
        "identical lookup publication rewrote persistent blocks"
    );
    connection.execute("DELETE FROM lookup_rows WHERE file_id=1", [])?;
    assert_eq!(connection.query_row(sql, [], |r| r.get::<_, i64>(0))?, 11);
    Ok(())
}

#[test]
fn selected_fact_replacement_preserves_other_consumers_of_each_key() -> Result<()> {
    let c = Connection::open_in_memory()?;
    register(&c)?;
    super::super::packed::register(&c)?;
    c.execute_batch(super::super::dictionary::SCHEMA)?;
    c.execute_batch("CREATE TABLE files_rows(id INTEGER PRIMARY KEY);
        CREATE TABLE facts(id INTEGER PRIMARY KEY,file_id INTEGER);

        CREATE TEMP TABLE resolution_dependencies(fact_id INTEGER,kind TEXT,lookup_key TEXT,found INTEGER);
        CREATE TEMP TABLE changed_files(id INTEGER PRIMARY KEY);
        CREATE TEMP TABLE dependent_files(id INTEGER PRIMARY KEY);
        CREATE TEMP TABLE affected_facts(id INTEGER PRIMARY KEY);
        CREATE VIEW fact_lookups AS SELECT j.first AS fact_id,b.key_id
            FROM lookup_blocks b,kodstar_posting_rows(b.payload,b.count) j;
        INSERT INTO files_rows VALUES(1); INSERT INTO facts VALUES(1,1),(2,1),(3,1);
        INSERT INTO resolution_dependencies VALUES(1,'name','target',1),(2,'name','target',0),(1,'name','other',0),(3,'name','other',1);")?;
    c.execute_batch(crate::infrastructure::index::dependencies::SCHEMA)?;
    publication::publish(&c, None)?;
    c.execute_batch(
        "INSERT INTO dependent_files VALUES(1); INSERT INTO affected_facts VALUES(1);
        DELETE FROM resolution_dependencies;",
    )?;
    selection::prepare_selected(&c)?;
    assert_eq!(
        c.query_row("SELECT sum(count) FROM lookup_blocks", [], |r| r
            .get::<_, usize>(0))?,
        4
    );
    c.execute_batch(
        "INSERT INTO resolution_dependencies VALUES(1,'name','target',0),(1,'name','other',1);",
    )?;
    publication::publish(&c, None)?;
    verify(&c)?;
    let rows = c.prepare("SELECT k.lookup_key,(SELECT json_group_array(json_array(first,second)) FROM kodstar_posting_rows(b.payload,b.count)) FROM lookup_blocks b JOIN lookup_keys k ON k.id=b.key_id ORDER BY k.lookup_key")?
        .query_map([], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        rows,
        vec![
            ("other".into(), "[[1,1],[3,1]]".into()),
            ("target".into(), "[[1,0],[2,0]]".into())
        ]
    );
    Ok(())
}

#[test]
fn fresh_publication_preserves_hits_and_misses_for_wide_and_compact_ids() -> Result<()> {
    for (first, buffered) in [
        (1_i64, true),
        (1, false),
        (i64::from(u32::MAX) + 1, false),
        (i64::MAX - 1, false),
    ] {
        let mut c = Connection::open_in_memory()?;
        register(&c)?;
        super::super::packed::register(&c)?;
        c.execute_batch(super::super::dictionary::SCHEMA)?;
        c.execute_batch("CREATE TABLE files_rows(id INTEGER PRIMARY KEY);
            CREATE TABLE facts(id INTEGER PRIMARY KEY,file_id INTEGER);
            CREATE TEMP TABLE resolution_dependencies(fact_id INTEGER,kind TEXT,lookup_key TEXT,found INTEGER);")?;
        c.execute_batch(crate::infrastructure::index::dependencies::SCHEMA)?;
        let tx = c.transaction()?;
        tx.execute("INSERT INTO files_rows VALUES(?1)", [first])?;
        tx.execute("INSERT INTO facts VALUES(?1,?1),(?1+1,?1)", [first])?;
        if buffered {
            tx.execute_batch(
                "CREATE TABLE atoms(id INTEGER PRIMARY KEY,value TEXT);
                INSERT INTO atoms VALUES(1,'rust');
                CREATE VIEW facts_rows AS SELECT id,file_id,1 AS language FROM facts;",
            )?;
            let mut batch = initial::Initial::new(&tx, 1 << 20, &crate::Cancellation::default())?
                .expect("fresh Rust transaction");
            for (fact, kind, found) in [
                (first, "scope", true),
                (first, "name", false),
                (first + 1, "name", false),
                (first, "name", true),
                (first, "scope", false),
            ] {
                assert!(batch.push(first, fact, kind, "f", found));
            }
            publication::publish(&tx, Some(batch.order()?))?;
        } else {
            tx.execute(
                "INSERT INTO resolution_dependencies VALUES
                (?1+1,'name','f',0),(?1,'name','f',1),(?1,'scope','f',0)",
                [first],
            )?;
            publication::publish(&tx, None)?;
        }
        tx.commit()?;
        let actual = c
            .prepare(
                "SELECT k.kind,p.first,p.second FROM lookup_blocks b
            JOIN lookup_keys k ON k.id=b.key_id,kodstar_posting_rows(b.payload,b.count) p
            ORDER BY k.kind,p.first",
            )?
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, bool>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(
            actual,
            vec![
                ("name".into(), first, true),
                ("name".into(), first + 1, false),
                ("scope".into(), first, false)
            ]
        );
    }
    Ok(())
}

#[test]
fn fresh_lookup_pages_keep_dense_ids_and_last_write_across_sql_and_parallel_sort() -> Result<()> {
    use super::super::{dictionary, fixed::Budget, packed};
    use crate::Cancellation;
    use rusqlite::types::Value;

    fn publish(buffered: bool, parallel: bool, mixed: bool) -> Result<Vec<Vec<Value>>> {
        let mut c = Connection::open_in_memory()?;
        packed::register(&c)?;
        register(&c)?;
        c.execute_batch(dictionary::SCHEMA)?;
        c.execute_batch(
            "PRAGMA foreign_keys=ON;
             CREATE TABLE files_rows(id INTEGER PRIMARY KEY);
             INSERT INTO files_rows VALUES(1),(2);
             CREATE TABLE facts(id INTEGER PRIMARY KEY,file_id INTEGER);
             WITH RECURSIVE seq(id) AS (VALUES(1) UNION ALL SELECT id+1 FROM seq WHERE id<4100)
             INSERT INTO facts SELECT id,id%2+1 FROM seq;
             CREATE TABLE atoms(id INTEGER PRIMARY KEY,value TEXT);
             INSERT INTO atoms VALUES(1,'rust');
             CREATE VIEW facts_rows AS SELECT id,file_id,1 AS language FROM facts;
             CREATE TEMP TABLE resolution_dependencies(fact_id INTEGER,kind TEXT,lookup_key TEXT,found INTEGER,
              PRIMARY KEY(fact_id,kind,lookup_key)) WITHOUT ROWID;"
        )?;
        c.execute_batch(SCHEMA)?;
        let tx = c.transaction()?;
        let mut journal = journal::Journal::new(&tx, 1 << 20);
        let cancel = Cancellation::default();
        if mixed {
            tx.execute("UPDATE atoms SET value='kotlin'", [])?;
        }
        if buffered {
            let budget = Budget::new(&tx, "lookup budget")?;
            journal.buffer_initial(&budget, &cancel)?;
        }
        for id in (1..=4100).rev() {
            let file = id % 2 + 1;
            let name = format!("한글/기호_{}", id % 137);
            journal.record(file, id, "scope", &name, true)?;
            journal.record(file, id, "name", "common", mixed && id == 1)?;
            if id % 3 == 0 {
                journal.record(file, id, "scope", &name, mixed && id == 3)?;
            }
        }
        if mixed {
            // The second range repeats a previous key, with the last outcome
            // in the opposite direction. A later SQL read must see it too.
            let mut more = journal::Journal::new(&tx, 1 << 20);
            more.start_runs(Budget::new(&tx, "range")?.as_ref(), &cancel)?;
            more.record(2, 1, "name", "common", true)?;
            more.record(2, 1, "name", "common", false)?;
            more.record(2, 3, "scope", "한글/기호_3", false)?;
            journal.append(more.into_ranges()?)?;
            if !parallel {
                journal.prepare_read()?;
            }
        }
        journal.publish(parallel, || Ok(()))?;
        dictionary::routing::collect(&tx)?;
        tx.commit()?;
        dictionary::verify(&c)?;
        let mut result = Vec::new();
        for sql in [
            "SELECT id,kind,lookup_key FROM lookup_keys ORDER BY id",
            "SELECT id,payload,last_id FROM dictionary_routes ORDER BY id",
            "SELECT group_id,file_id,payload FROM lookup_pages ORDER BY id",
        ] {
            let mut read = c.prepare(sql)?;
            let rows = read.query_map([], |r| (0..3).map(|i| r.get(i)).collect())?;
            for row in rows {
                result.push(row?);
            }
        }
        Ok(result)
    }
    let sql = publish(false, false, false)?;
    assert!(!sql.is_empty());
    assert_eq!(publish(true, false, false)?, sql);
    assert_eq!(publish(true, true, false)?, sql);
    assert_eq!(publish(true, true, true)?, sql);
    assert_eq!(publish(true, false, true)?, sql);
    Ok(())
}
