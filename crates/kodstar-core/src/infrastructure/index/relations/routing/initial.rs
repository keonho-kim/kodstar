// Purpose: 빈 관계 저장소의 역조회 페이지와 공유 집합의 참조 수를 같은 순회에서 구축.
// Pattern: Transactional Batch.
// Usage: bulk가 분석 트랜잭션 안에서 begin과 finish를 호출하고 실패하면 롤백한다.
// Related: crates/kodstar-core/src/infrastructure/index/relations/bulk.rs, crates/kodstar-core/src/infrastructure/index/relations/mod.rs, crates/kodstar-core/src/infrastructure/index/relations/groups.rs.

use super::super::{INSERT_TRIGGERS, groups};
use super::{codec, packed};
use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use rusqlite::{Connection, Statement, params};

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
}

impl Pages {
    // No consumer may use the incomplete reverse index or set counts before
    // finish(). DDL changes and data are committed or rolled back together.
    pub(in super::super) fn begin(
        c: &Connection,
        rows: usize,
        budget: usize,
    ) -> Result<Option<Self>> {
        let count = rows.saturating_mul(4).min(WIDTH * 512);
        let capacity = budget.saturating_sub(SCRATCH) / size_of::<Posting>();
        if c.is_autocommit() || rows < WIDTH || count > capacity {
            return Ok(None);
        }
        let empty: bool = c.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM relation_blocks)
                AND NOT EXISTS(SELECT 1 FROM relation_route_pages)
                AND NOT EXISTS(SELECT 1 FROM relation_id_ranges)
                AND NOT EXISTS(SELECT 1 FROM relation_sets)",
            [],
            |r| r.get(0),
        )?;
        let mut items = Vec::new();
        if !empty || items.try_reserve_exact(count).is_err() || items.capacity() > capacity {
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
        Ok(Some(Self { items }))
    }

    pub(in super::super) fn finish(mut self, c: &Connection, cancel: &Cancellation) -> Result<()> {
        let _span = tracing::info_span!("build_relation_routes").entered();
        self.build(c, cancel)?;
        cancel.check()?;
        for (_, ddl) in INSERT_TRIGGERS {
            c.execute_batch(ddl)?;
        }
        Ok(())
    }

    fn build(&mut self, c: &Connection, cancel: &Cancellation) -> Result<()> {
        let values = ["(?1,?2,?,?)"; BATCH].join(",");
        let mut insert = c.prepare(&format!(
            "INSERT INTO relation_route_pages(kind,page,entity,payload) VALUES {values}"
        ))?;
        let mut tail = c.prepare("INSERT INTO relation_route_pages VALUES(?,?,?,?)")?;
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
                self.write(&mut insert, &mut tail, page, cancel)?;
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
            for (kind, entity) in codec::pairs(routes)? {
                if self.items.len() == self.items.capacity() {
                    return Err(packed::invalid().into());
                }
                self.items.push(Posting {
                    kind: kind as u8,
                    entity,
                    slot,
                });
            }
        }
        self.write(&mut insert, &mut tail, page, cancel)
    }

    fn write(
        &mut self,
        insert: &mut Statement<'_>,
        tail: &mut Statement<'_>,
        page: i64,
        cancel: &Cancellation,
    ) -> Result<()> {
        cancel.check()?;
        self.items.sort_unstable();
        let mut payload = Vec::with_capacity(WIDTH * 2);
        for kind in self.items.chunk_by(|a, b| a.kind == b.kind) {
            let groups = || kind.chunk_by(|a, b| a.entity == b.entity);
            // Bind the common key prefix once for all full batches of this
            // kind. A short tail uses single inserts without NULL padding.
            let full = groups().count() / BATCH * BATCH;
            insert.raw_bind_parameter(1, kind[0].kind)?;
            insert.raw_bind_parameter(2, page)?;
            for (i, group) in groups().enumerate() {
                if i.is_multiple_of(BATCH) {
                    cancel.check()?;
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
                let entity = group[0].entity;
                if i < full {
                    let slot = i % BATCH;
                    insert.raw_bind_parameter(3 + slot * 2, entity)?;
                    insert.raw_bind_parameter(4 + slot * 2, payload.as_slice())?;
                    if slot + 1 == BATCH && insert.raw_execute()? != BATCH {
                        return Err(packed::invalid().into());
                    }
                } else if tail.execute(params![group[0].kind, entity, page, payload])? != 1 {
                    return Err(packed::invalid().into());
                }
            }
        }
        self.items.clear();
        Ok(())
    }
}
