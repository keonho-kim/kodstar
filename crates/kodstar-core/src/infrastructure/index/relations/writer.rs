// Purpose: 블록 공개 중 준비된 SQL과 숫자 검색 경로 배치를 재사용.
// Pattern: Single Writer and Bounded Batch.
// Usage: 관계 publication·부분 무효화가 한 transaction에서 소유.
// Related: crates/kodstar-core/src/infrastructure/index/relations/mod.rs, crates/kodstar-core/src/infrastructure/index/relations/publication.rs.

use super::{Relation, codec, routing, sets};
use rusqlite::{Connection, Result, Statement, params};

pub(super) struct Writer<'a> {
    connection: &'a Connection,
    previous: Statement<'a>,
    remove_id: Statement<'a>,
    remove_block: Statement<'a>,
    block: Statement<'a>,
    ids: Statement<'a>,
    sets: sets::Writer<'a>,
}

impl<'a> Writer<'a> {
    pub fn new(c: &'a Connection) -> Result<Self> {
        Ok(Self {
            connection: c,
            previous: c.prepare("SELECT first,last FROM relation_id_ranges WHERE block=?1")?,
            remove_id: c.prepare("DELETE FROM relation_id_ranges WHERE first=?1 AND block=?2")?,
            remove_block: c.prepare("DELETE FROM relation_blocks WHERE id=?1")?,
            block: c.prepare("INSERT INTO relation_blocks(id,file_id,source_id,count,payload,routes) VALUES(nullif(?1,0),?2,?3,?4,?5,?6) ON CONFLICT(id) DO UPDATE SET count=excluded.count,payload=excluded.payload,routes=excluded.routes WHERE relation_blocks.count<>excluded.count OR relation_blocks.payload<>excluded.payload OR relation_blocks.routes<>excluded.routes")?,
            ids: c.prepare("INSERT OR IGNORE INTO relation_id_ranges(first,last,block) VALUES(?1,?2,?3)")?,
            sets: sets::Writer::new(c)?,
        })
    }

    pub(super) fn encode(&mut self, rows: &[Relation]) -> Result<(Vec<u8>, Vec<u8>)> {
        Ok((codec::encode(rows, &mut self.sets)?, routing::encode(rows)?))
    }

    pub fn store(&mut self, block: i64, file: i64, source: i64, rows: &[Relation]) -> Result<i64> {
        let ranges = super::addresses::ranges(rows.iter().map(|row| row.id))?;
        if block != 0 {
            // Close the read cursor before changing its index. Unchanged mappings stay live.
            let mut stale = smallvec::SmallVec::<[i64; 4]>::new();
            let mut previous = self.previous.query([block])?;
            while let Some(row) = previous.next()? {
                let pair = (row.get(0)?, row.get(1)?);
                if ranges.binary_search(&pair).is_err() {
                    if stale.len() >= 128 {
                        return Err(super::invalid());
                    }
                    stale.push(pair.0);
                }
            }
            drop(previous);
            for first in stale {
                self.remove_id.execute(params![first, block])?;
            }
        }
        if rows.is_empty() {
            self.remove_block.execute([block])?;
            return Ok(block);
        }
        let (payload, routes) = self.encode(rows)?;
        self.block
            .execute(params![block, file, source, rows.len(), payload, routes])?;
        let block = if block == 0 {
            self.connection.last_insert_rowid()
        } else {
            block
        };
        for (first, last) in ranges {
            self.ids.execute(params![first, last, block])?;
        }
        Ok(block)
    }
}
