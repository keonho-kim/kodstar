// Purpose: 최초 SQL 조회 근거의 사전 생성과 숫자 정렬을 한 번의 문자열 순회로 결합한다.
// Pattern: Packed Sort Key.
// Usage: 빈 사전과 빈 역조회 페이지를 가진 트랜잭션에서만 사용한다.
// Related: crates/kodstar-core/src/infrastructure/index/dependencies/publication.rs, crates/kodstar-core/src/infrastructure/index/dictionary/initial.rs.

use super::super::dictionary::initial::Writer;
use crate::domain::diagnostics::{Error, Result};
use rusqlite::{Connection, limits::Limit};

pub(super) struct Layout {
    key_shift: u32,
    file_shift: u32,
}

impl Layout {
    // Unsigned order matches (file, key, fact). The low bit carries found.
    pub(super) fn new(files: u64, keys: u64, facts: u64) -> Option<Self> {
        let bits = |v: u64| u64::BITS - v.leading_zeros();
        let key_shift = bits(facts) + 1;
        let file_shift = key_shift + bits(keys);
        (file_shift < 64 && file_shift + bits(files) <= 64).then_some(Self {
            key_shift,
            file_shift,
        })
    }

    pub(super) fn pack(&self, file: u64, key: u64, fact: u64, found: bool) -> u64 {
        (file << self.file_shift) | (key << self.key_shift) | (fact << 1) | u64::from(found)
    }

    pub(super) fn unpack(&self, value: u64) -> (i64, i64, i64, bool) {
        let file = value >> self.file_shift;
        let key = (value & ((1 << self.file_shift) - 1)) >> self.key_shift;
        let fact = (value & ((1 << self.key_shift) - 1)) >> 1;
        (key as i64, file as i64, fact as i64, value & 1 != 0)
    }
}

pub(super) fn publish(c: &Connection) -> Result<bool> {
    let fresh: bool = c.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM dictionary_blocks)
         AND NOT EXISTS(SELECT 1 FROM dictionary_routes)
         AND NOT EXISTS(SELECT 1 FROM facts WHERE id<=0)
         AND NOT EXISTS(SELECT 1 FROM files_rows WHERE id<=0)",
        [],
        |r| r.get(0),
    )?;
    if !fresh {
        return Ok(false);
    }
    let (files, facts, count): (u64, u64, usize) = c.query_row(
        "SELECT coalesce((SELECT max(id) FROM files_rows),0),
                coalesce((SELECT max(id) FROM facts),0),
                (SELECT count(*) FROM resolution_dependencies)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if count == 0 {
        return Ok(true);
    }
    let Some(layout) = Layout::new(files, count as u64, facts) else {
        return Ok(false);
    };
    let budget = (c.limit(Limit::SQLITE_LIMIT_LENGTH)? as usize / 2).min(16 << 20);
    let max = budget / size_of::<u64>();
    let mut postings = Vec::new();
    if count > max || postings.try_reserve_exact(count).is_err() || postings.capacity() > max {
        return Ok(false);
    }
    // Oversized keys use the digest-backed overflow format. Decide before
    // inserting even one block so the fallback has a clean transaction.
    if c.query_row(
        "SELECT EXISTS(SELECT 1 FROM resolution_dependencies
            WHERE length(CAST(lookup_key AS BLOB))>65536)",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(false);
    }
    let mut keys = Writer::new(c)?;
    let mut select = c.prepare(
        "SELECT d.kind,d.lookup_key,f.file_id,d.fact_id,d.found
         FROM resolution_dependencies d CROSS JOIN facts f ON f.id=d.fact_id
         ORDER BY d.kind,d.lookup_key",
    )?;
    let mut rows = select.query([])?;
    while let Some(row) = rows.next()? {
        let kind = row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?;
        let key = row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
        let id = keys.intern(kind, key)?;
        let file = row.get(2)?;
        if file == 0 || file > files || postings.len() == count {
            return Err(Error::operation("invalid lookup posting range"));
        }
        postings.push(layout.pack(file, id as u64, row.get(3)?, row.get(4)?));
    }
    drop(rows);
    drop(select);
    if postings.len() != count {
        return Err(Error::operation("missing lookup evidence owner"));
    }
    keys.finish()?;
    postings.sort_unstable();
    super::publication::write_pages(c, postings.into_iter().map(|v| Ok(layout.unpack(v))))?;
    Ok(true)
}
