// Purpose: 정렬된 조회 근거를 기존 페이지 경계에 맞춰 압축하고 여러 페이지를 한 번에 저장한다.
// Pattern: Bounded Write Batch.
// Usage: 새 파일의 write_pages가 정규 gap을 생성하고 파일·키·part 순으로 전달한다.
// Related: crates/kodstar-core/src/infrastructure/index/dependencies/publication.rs, crates/kodstar-core/src/infrastructure/index/dependencies/pages/codec.rs.

use super::{Row, codec};
use crate::infrastructure::index::packed::codec::invalid;
use rusqlite::{Connection, Result, Statement, limits::Limit};

const BATCH: usize = 16;
const ROW_ALLOWANCE: usize = 40;

pub(in crate::infrastructure::index::dependencies) struct Writer<'a> {
    connection: &'a Connection,
    insert: Statement<'a>,
    limit: usize,
    pending: usize,
    bytes: usize,
    file: i64,
    group: i64,
    slots: usize,
    estimate: usize,
    page: Vec<u8>,
}

impl<'a> Writer<'a> {
    pub fn new(connection: &'a Connection) -> Result<Self> {
        let limit =
            (connection.limit(Limit::SQLITE_LIMIT_LENGTH)? as usize / 16).min(codec::MAX_BYTES);
        let values = ["(?,?,?,?)"; BATCH].join(",");
        let insert = connection.prepare(&format!(
            "WITH batch(g,f,n,data) AS (VALUES {values})
             INSERT INTO lookup_pages(group_id,file_id,count,payload)
             SELECT * FROM batch WHERE g IS NOT NULL"
        ))?;
        Ok(Self {
            connection,
            insert,
            limit,
            pending: 0,
            bytes: 0,
            file: 0,
            group: 0,
            slots: 0,
            estimate: 0,
            page: Vec::new(),
        })
    }

    pub fn push(&mut self, file: i64, row: &mut Row) -> Result<()> {
        if row.key <= 0 || file <= 0 {
            return Err(invalid());
        }
        let group = (row.key - 1) / 128;
        let bytes = row.payload.len() + ROW_ALLOWANCE;
        if self.file != file
            || self.group != group
            || self.slots == codec::SLOTS
            || self.estimate + bytes > codec::MAX_BYTES
        {
            self.stage()?;
        }
        self.group = group;
        self.file = file;
        row.slot = self.slots;
        codec::append(&mut self.page, group, row)?;
        self.slots += 1;
        self.estimate += bytes;
        Ok(())
    }

    fn stage(&mut self) -> Result<()> {
        if self.slots == 0 {
            return Ok(());
        }
        if self.pending == BATCH || self.bytes + self.page.len() > self.limit {
            self.flush()?;
        }
        let at = self.pending * 4;
        self.insert.raw_bind_parameter(at + 1, self.group)?;
        self.insert.raw_bind_parameter(at + 2, self.file)?;
        self.insert.raw_bind_parameter(at + 3, self.slots)?;
        self.insert
            .raw_bind_parameter(at + 4, self.page.as_slice())?;
        self.pending += 1;
        self.bytes += self.page.len();
        self.page.clear();
        self.slots = 0;
        self.estimate = 0;
        // Keep one individually valid large page only for its own statement.
        if self.bytes >= self.limit {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        if self.pending == 0 {
            return Ok(());
        }
        if self.insert.raw_execute()? != self.pending {
            return Err(invalid());
        }
        codec::rowid(self.connection.last_insert_rowid(), codec::SLOTS - 1)?;
        self.insert.clear_bindings();
        self.bytes = 0;
        self.pending = 0;
        Ok(())
    }

    pub fn finish(mut self) -> Result<()> {
        self.stage()?;
        self.flush()
    }
}
