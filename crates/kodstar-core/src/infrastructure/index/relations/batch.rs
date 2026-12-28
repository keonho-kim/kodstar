// Purpose: 전체 해석의 새 블록과 연속 ID 주소를 제한된 단위로 같은 트랜잭션에 기록.
// Pattern: Bounded Write Batch.
// Usage: merge가 새 블록만 넘기고 기존 블록 변경 전과 종료 시 flush.
// Related: crates/kodstar-core/src/infrastructure/index/relations/merge.rs, crates/kodstar-core/src/infrastructure/index/relations/mod.rs.

use super::{Relation, Writer, invalid};
use rusqlite::{Connection, Result, Statement};

const SIZE: usize = 16;
pub(super) struct Batch<'a> {
    blocks: Statement<'a>,
    ranges: Statement<'a>,
    next: i64,
    pending: usize,
    bytes: usize,
    limit: usize,
}

impl<'a> Batch<'a> {
    pub(super) fn new(c: &'a Connection, next: i64) -> Result<Self> {
        let values = |row| std::iter::repeat_n(row, SIZE).collect::<Vec<_>>().join(",");
        let blocks = c.prepare(&format!(
            "WITH batch(id,file,source,n,payload,routes) AS (VALUES {})
            INSERT INTO relation_blocks(id,file_id,source_id,count,payload,routes)
            SELECT * FROM batch WHERE id IS NOT NULL",
            values("(?,?,?,?,?,?)")
        ))?;
        let ranges = c.prepare(&format!(
            "WITH batch(first,last,block) AS (VALUES {})
            INSERT INTO relation_id_ranges(first,last,block)
            SELECT * FROM batch WHERE block IS NOT NULL",
            values("(?,?,?)")
        ))?;
        let limit =
            (c.limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH)? as usize / 16).min(65536);
        Ok(Self {
            blocks,
            ranges,
            next,
            pending: 0,
            bytes: 0,
            limit,
        })
    }

    pub(super) fn push(
        &mut self,
        writer: &mut Writer<'_>,
        file: i64,
        source: i64,
        rows: &[Relation],
    ) -> Result<()> {
        let first = rows.first().ok_or_else(invalid)?.id;
        let last = rows.last().ok_or_else(invalid)?.id;
        // Prior assigns consecutive IDs only on the fresh, non-differential path.
        // The codec checks strict ordering independently.
        if first.checked_add(rows.len() as i64 - 1) != Some(last) {
            return Err(invalid());
        }
        let (payload, routes) = writer.encode(rows)?;
        let bytes = payload.len() + routes.len();
        if self.pending == SIZE || self.bytes.saturating_add(bytes) > self.limit {
            self.flush()?;
        }
        self.next = self.next.checked_add(1).ok_or_else(invalid)?;
        let offset = self.pending * 6;
        self.blocks.raw_bind_parameter(offset + 1, self.next)?;
        self.blocks.raw_bind_parameter(offset + 2, file)?;
        self.blocks.raw_bind_parameter(offset + 3, source)?;
        self.blocks.raw_bind_parameter(offset + 4, rows.len())?;
        self.blocks.raw_bind_parameter(offset + 5, payload)?;
        self.blocks.raw_bind_parameter(offset + 6, routes)?;
        let offset = self.pending * 3;
        self.ranges.raw_bind_parameter(offset + 1, first)?;
        self.ranges.raw_bind_parameter(offset + 2, last)?;
        self.ranges.raw_bind_parameter(offset + 3, self.next)?;
        self.bytes += bytes;
        self.pending += 1;
        // An individually valid large block must not keep another block live.
        if self.bytes >= self.limit {
            self.flush()?;
        }
        Ok(())
    }

    pub(super) fn flush(&mut self) -> Result<()> {
        if self.pending == 0 {
            return Ok(());
        }
        if self.blocks.raw_execute()? != self.pending || self.ranges.raw_execute()? != self.pending
        {
            return Err(invalid());
        }
        self.blocks.clear_bindings();
        self.ranges.clear_bindings();
        self.pending = 0;
        self.bytes = 0;
        Ok(())
    }
}

#[test]
fn failed_publication_keeps_committed_links_and_retry_publishes_every_target()
-> crate::domain::diagnostics::Result<()> {
    use super::super::packed;
    use super::{SCHEMA, publish_full, tests::parents};
    let mut c = Connection::open_in_memory()?;
    parents(&c)?;
    packed::register(&c)?;
    c.execute_batch(SCHEMA)?;
    c.execute_batch("PRAGMA foreign_keys=ON;
        INSERT INTO files_rows VALUES(1);
        WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<1050)
        INSERT INTO symbols_rows SELECT n FROM seq;
        INSERT INTO facts_rows SELECT id,1 FROM symbols_rows;
        INSERT INTO relationships VALUES(1,1,1,2,NULL,'resolved','fixture',NULL);
        CREATE TEMP TABLE resolution_relationships(id INTEGER PRIMARY KEY,fact_id INTEGER,
            source_id INTEGER,target_id INTEGER,external_key TEXT,resolution TEXT,rule TEXT,reason TEXT);
        INSERT INTO resolution_relationships SELECT id,id,id,1,NULL,'resolved','fixture',NULL
            FROM facts WHERE id>1;
        CREATE TEMP TRIGGER fail_last BEFORE INSERT ON relation_blocks
            WHEN NEW.source_id=1050 BEGIN SELECT RAISE(ABORT,'stop publication'); END;")?;
    let tx = c.transaction()?;
    let failure = publish_full(&tx, &crate::Cancellation::default())
        .expect_err("the last block must abort publication");
    assert!(failure.to_string().contains("stop publication"));
    tx.rollback()?;
    let links = |c: &Connection| {
        c.prepare("SELECT source_id,target_id FROM relationships ORDER BY source_id")?
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<Result<Vec<_>>>()
    };
    assert_eq!(links(&c)?, vec![(1, 2)]);
    c.execute_batch("DROP TRIGGER fail_last")?;
    let tx = c.transaction()?;
    publish_full(&tx, &crate::Cancellation::default())?;
    tx.commit()?;
    let expected = std::iter::once((1, 2))
        .chain((2..=1050).map(|source| (source, 1)))
        .collect::<Vec<_>>();
    assert_eq!(links(&c)?, expected);
    super::verify(&c)?;
    Ok(())
}
