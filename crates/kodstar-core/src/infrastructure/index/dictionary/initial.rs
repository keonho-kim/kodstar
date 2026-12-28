// Purpose: 정렬된 조회 키를 압축 블록과 연속 ID 페이지로 한 번씩 기록한다.
// Pattern: Streaming Bulk Writer.
// Usage: 빈 사전에서 메모리 정렬 결과 또는 스테이징 커서를 순서대로 소비한다.
// Related: crates/kodstar-core/src/infrastructure/index/dependencies/initial.rs, crates/kodstar-core/src/infrastructure/index/dependencies/compact.rs, crates/kodstar-core/src/infrastructure/index/dictionary/codec.rs.

use super::{codec, routing::codec as routes};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
};
use rusqlite::{Connection, Statement, params};

const WIDTH: usize = routes::WIDTH;

pub(in crate::infrastructure::index) fn publish<'a>(
    c: &Connection,
    keys: impl Iterator<Item = (&'a str, &'a str)>,
    cancel: &Cancellation,
) -> Result<()> {
    let mut writer = Writer::new(c)?;
    for (kind, key) in keys {
        cancel.check()?;
        writer.intern(kind, key)?;
    }
    writer.finish()?;
    cancel.check()
}

pub(in crate::infrastructure::index) struct Writer<'a> {
    insert: Statement<'a>,
    route: Statement<'a>,
    dirty: Statement<'a>,
    page: [i64; WIDTH],
    last_id: usize,
    block: i64,
    kind: String,
    first: String,
    last: String,
    count: usize,
    bytes: usize,
    payload: Vec<u8>,
}

impl<'a> Writer<'a> {
    pub(in crate::infrastructure::index) fn new(c: &'a Connection) -> Result<Self> {
        Ok(Self {
            insert: c.prepare(
                "INSERT INTO dictionary_blocks(id,kind,first,last,count,payload)
                VALUES(?1,?2,?3,?4,?5,?6)",
            )?,
            route: c
                .prepare("INSERT INTO dictionary_routes(id,payload,last_id) VALUES(?1,?2,?3)")?,
            dirty: c.prepare(
                "INSERT OR IGNORE INTO dictionary_dirty_routes SELECT id FROM dictionary_routes",
            )?,
            page: [0; WIDTH],
            last_id: 0,
            block: 0,
            kind: String::new(),
            first: String::new(),
            last: String::new(),
            count: 0,
            bytes: 0,
            payload: Vec::new(),
        })
    }

    // Both callers supply binary-ordered keys of at most 64 KiB. Equal keys
    // must retain their ID even at a block or route page boundary.
    pub(in crate::infrastructure::index) fn intern(
        &mut self,
        kind: &str,
        key: &str,
    ) -> Result<usize> {
        if self.count != 0 && self.kind == kind && self.last == key {
            return Ok(self.last_id);
        }
        if self.kind != kind || self.count == 32 || self.bytes + key.len() > 65536 {
            self.flush_block()?;
        }
        if self.count == 0 {
            self.block += 1;
            kind.clone_into(&mut self.kind);
            key.clone_into(&mut self.first);
        }
        let slot = self.last_id % WIDTH;
        self.last_id += 1;
        self.page[slot] = self.block;
        if slot == WIDTH - 1 {
            self.flush_page()?;
        }
        codec::append(&mut self.payload, self.last_id as i64, &self.last, key);
        key.clone_into(&mut self.last);
        self.count += 1;
        self.bytes += key.len();
        Ok(self.last_id)
    }

    fn flush_block(&mut self) -> Result<()> {
        if self.count == 0 {
            return Ok(());
        }
        if self.insert.execute(params![
            self.block,
            self.kind,
            self.first,
            self.last,
            self.count,
            self.payload
        ])? != 1
        {
            return Err(Error::operation("missing initial dictionary block"));
        }
        self.count = 0;
        self.bytes = 0;
        self.last.clear();
        self.payload.clear();
        Ok(())
    }

    fn flush_page(&mut self) -> Result<()> {
        let group = (self.last_id - 1) / WIDTH;
        if self
            .route
            .execute(params![group, routes::encode(&self.page), self.last_id])?
            != 1
        {
            return Err(Error::operation("missing initial dictionary route"));
        }
        self.page.fill(0);
        Ok(())
    }

    pub(in crate::infrastructure::index) fn finish(mut self) -> Result<()> {
        self.flush_block()?;
        if !self.last_id.is_multiple_of(WIDTH) {
            self.flush_page()?;
        }
        // Both entry points require an empty dictionary. Every route now
        // belongs to this pass and must participate in the live-key check.
        self.dirty.execute([])?;
        Ok(())
    }
}
