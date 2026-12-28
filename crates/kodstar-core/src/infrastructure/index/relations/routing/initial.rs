// Purpose: 전체 관계 저장의 역조회 페이지와 공유 집합의 참조 수를 같은 순회에서 구축.
// Pattern: Transactional Batch.
// Usage: 메모리 및 SQL 일괄 저장이 분석 트랜잭션 안에서 시작하고 실패하면 롤백한다.
// Related: crates/kodstar-core/src/infrastructure/index/relations/bulk.rs, crates/kodstar-core/src/infrastructure/index/relations/mod.rs, crates/kodstar-core/src/infrastructure/index/relations/groups.rs.

use super::super::{INSERT_TRIGGERS, groups};
use super::{codec, packed};
use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use rusqlite::{Connection, Statement};

const BATCH: usize = 64;
const WIDTH: usize = codec::WIDTH as usize;
// Each gap fits in two bytes. Reserve the batch, the current page, the decoders
// for one block (512 pairs, 128 set IDs), and the prepared INSERT statements.
const SCRATCH: usize = (BATCH + 1) * WIDTH * 2 + 512 * size_of::<(i64, i64)>() + 64 * 1024;

#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct Posting {
    kind: u8,
    entity: i64,
    slot: u16,
}

pub(in super::super) struct Pages {
    items: Vec<Posting>,
    count: usize,
}

impl Pages {
    // No consumer may use the incomplete reverse index or set counts before
    // finish(). DDL changes and data are committed or rolled back together.
    pub(in super::super) fn begin(
        c: &Connection,
        rows: usize,
        budget: usize,
    ) -> Result<Option<Self>> {
        let empty: bool = c.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM relation_blocks)
                AND NOT EXISTS(SELECT 1 FROM relation_route_pages)
                AND NOT EXISTS(SELECT 1 FROM relation_id_ranges)
                AND NOT EXISTS(SELECT 1 FROM relation_sets)",
            [],
            |r| r.get(0),
        )?;
        if !empty {
            return Ok(None);
        }
        Self::reserve(c, rows, budget)
    }

    // Full SQL resolution has already published bases so that member lookup
    // can inspect them. Rebuild their routes together with the new blocks.
    pub(in super::super) fn staged(c: &Connection) -> Result<Option<Self>> {
        if c.is_autocommit()
            || c.query_row("SELECT EXISTS(SELECT 1 FROM relation_prior)", [], |r| {
                r.get::<_, bool>(0)
            })?
        {
            return Ok(None);
        }
        let pending: usize =
            c.query_row("SELECT count(*) FROM resolution_relationships", [], |r| {
                r.get(0)
            })?;
        let budget =
            (c.limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH)? as usize / 2).min(16 << 20);
        Self::append(c, pending, budget)
    }

    pub(in super::super) fn append(
        c: &Connection,
        pending: usize,
        budget: usize,
    ) -> Result<Option<Self>> {
        if pending < WIDTH {
            return Ok(None);
        }
        let bases: usize = c.query_row(
            "SELECT coalesce(sum(count),0) FROM relation_blocks",
            [],
            |r| r.get(0),
        )?;
        let pages = Self::reserve(c, pending.saturating_add(bases), budget)?;
        if pages.is_some() && bases > 0 {
            c.execute_batch("DELETE FROM relation_route_pages; UPDATE relation_sets SET refs=0;")?;
        }
        Ok(pages)
    }

    fn reserve(c: &Connection, rows: usize, budget: usize) -> Result<Option<Self>> {
        let count = rows.saturating_mul(4).min(WIDTH * 512);
        let capacity = budget.saturating_sub(SCRATCH) / size_of::<Posting>();
        if c.is_autocommit() || rows < WIDTH || count > capacity {
            return Ok(None);
        }
        let mut matches = c.prepare(
            "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema
             WHERE type='trigger' AND name=?1 AND sql=?2)",
        )?;
        for (name, ddl) in INSERT_TRIGGERS {
            if !matches.query_row([name, ddl.trim_end_matches(';')], |r| r.get::<_, bool>(0))? {
                return Ok(None);
            }
        }
        drop(matches);
        for (name, _) in INSERT_TRIGGERS {
            c.execute_batch(&format!("DROP TRIGGER main.{name}"))?;
        }
        Ok(Some(Self {
            items: Vec::new(),
            count,
        }))
    }

    pub(in super::super) fn finish(mut self, c: &Connection, cancel: &Cancellation) -> Result<()> {
        let _span = tracing::info_span!("build_relation_routes").entered();
        // The source rows and their strings are gone now. Reuse that same
        // operation budget. An allocation failure aborts this transaction.
        self.items
            .try_reserve_exact(self.count)
            .map_err(|e| crate::Error::caused_by("reserve relation route postings", e))?;
        self.build(c, cancel)?;
        cancel.check()?;
        for (_, ddl) in INSERT_TRIGGERS {
            c.execute_batch(ddl)?;
        }
        Ok(())
    }

    fn build(&mut self, c: &Connection, cancel: &Cancellation) -> Result<()> {
        let values = ["(?,?)"; BATCH].join(",");
        let mut insert = c.prepare(&format!(
            "INSERT INTO relation_route_pages(kind,page,entity,payload)
             SELECT ?1,?2,column1,column2 FROM (VALUES {values}) WHERE column1 IS NOT NULL"
        ))?;
        let mut reference = c.prepare("UPDATE relation_sets SET refs=refs+1 WHERE id=?1")?;
        let mut select =
            c.prepare("SELECT id,routes,payload,count FROM relation_blocks ORDER BY id")?;
        let mut blocks = select.query([])?;
        let mut page = 0;
        while let Some(row) = blocks.next()? {
            cancel.check()?;
            let id: i64 = row.get(0)?;
            if id <= 0 {
                return Err(packed::invalid().into());
            }
            let next = (id - 1) / codec::WIDTH;
            if next != page {
                self.write(&mut insert, page, cancel)?;
                page = next;
            }
            // references() validates the block and counts a repeated set only
            // once per block. A missing set must abort before publication.
            let payload = row.get_ref(2)?.as_blob().map_err(rusqlite::Error::from)?;
            for set in groups::references(payload, row.get(3)?)? {
                if reference.execute([set])? != 1 {
                    return Err(packed::invalid().into());
                }
            }
            let slot = ((id - 1) % codec::WIDTH) as u16;
            let routes = row.get_ref(1)?.as_blob().map_err(rusqlite::Error::from)?;
            codec::visit_pairs(routes, |kind, entity| {
                if self.items.len() == self.items.capacity() {
                    return Err(packed::invalid());
                }
                self.items.push(Posting {
                    kind: kind as u8,
                    entity,
                    slot,
                });
                Ok(())
            })?;
        }
        self.write(&mut insert, page, cancel)
    }

    fn write(
        &mut self,
        insert: &mut Statement<'_>,
        page: i64,
        cancel: &Cancellation,
    ) -> Result<()> {
        cancel.check()?;
        self.items.sort_unstable();
        let mut payload = Vec::with_capacity(WIDTH * 2);
        for kind in self.items.chunk_by(|a, b| a.kind == b.kind) {
            let mut pending = 0;
            for group in kind.chunk_by(|a, b| a.entity == b.entity) {
                if pending == 0 {
                    cancel.check()?;
                    insert.raw_bind_parameter(1, kind[0].kind)?;
                    insert.raw_bind_parameter(2, page)?;
                }
                payload.clear();
                let mut prev = -1;
                for item in group {
                    let slot = i64::from(item.slot);
                    if slot <= prev {
                        return Err(packed::invalid().into());
                    }
                    packed::integer(&mut payload, (slot - prev) as u64);
                    prev = slot;
                }
                insert.raw_bind_parameter(3 + pending * 2, group[0].entity)?;
                insert.raw_bind_parameter(4 + pending * 2, payload.as_slice())?;
                pending += 1;
                if pending == BATCH {
                    if insert.raw_execute()? != BATCH {
                        return Err(packed::invalid().into());
                    }
                    insert.clear_bindings();
                    pending = 0;
                }
            }
            if pending != 0 && insert.raw_execute()? != pending {
                return Err(packed::invalid().into());
            }
            insert.clear_bindings();
        }
        self.items.clear();
        Ok(())
    }
}
