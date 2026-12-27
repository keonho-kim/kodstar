// Purpose: 정렬된 고유 조회 키를 처음 저장할 때 압축 블록과 연속 ID 페이지를 순차 기록.
// Pattern: Streaming Bulk Writer.
// Usage: 빈 사전에서 수집이 끝난 메모리 의존성만 빌려 쓰고, 기존 사전 병합은 publication이 담당.
// Related: crates/kodstar-core/src/infrastructure/index/dependencies/initial.rs, crates/kodstar-core/src/infrastructure/index/dictionary/codec.rs, crates/kodstar-core/src/infrastructure/index/dictionary/routing/codec.rs.

use super::{codec, routing::codec as routes};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
};
use rusqlite::{Connection, Statement, params};

const WIDTH: usize = routes::WIDTH;

// Input comes from the bounded evidence arena (each key fits in u16). One
// block retains at most 32 keys and 64 KiB of uncompressed text, as in the
// incremental writer. No borrowed key outlives this call.
pub(in crate::infrastructure::index) fn publish<'a>(
    c: &Connection,
    keys: impl Iterator<Item = (&'a str, &'a str)>,
    cancel: &Cancellation,
) -> Result<()> {
    let mut insert = c.prepare(
        "INSERT INTO dictionary_blocks(id,kind,first,last,count,payload)
         VALUES(?1,?2,?3,?4,?5,?6)",
    )?;
    let mut route =
        c.prepare("INSERT INTO dictionary_routes(id,payload,last_id) VALUES(?1,?2,?3)")?;
    let mut dirty = c.prepare("INSERT OR IGNORE INTO dictionary_dirty_routes VALUES(?1)")?;
    let mut page = [0i64; WIDTH];
    let mut payload = Vec::new();
    let mut keys = keys.peekable();
    let mut last_id = 0;
    let mut block = 0i64;
    while let Some((kind, first)) = keys.next() {
        cancel.check()?;
        block += 1;
        payload.clear();
        let mut count = 0usize;
        let mut size = 0;
        let mut previous = "";
        let mut key = first;
        loop {
            let slot = last_id % WIDTH;
            last_id += 1;
            page[slot] = block;
            if slot == WIDTH - 1 {
                write_page(&mut route, &mut dirty, last_id, &page)?;
                page.fill(0);
            }
            codec::append(&mut payload, last_id as i64, previous, key);
            previous = key;
            count += 1;
            size += key.len();
            let Some((_, next)) =
                keys.next_if(|&(k, text)| k == kind && count < 32 && size + text.len() <= 65536)
            else {
                break;
            };
            key = next;
        }
        if insert.execute(params![block, kind, first, key, count, payload])? != 1 {
            return Err(Error::operation("missing initial dictionary block"));
        }
    }
    if !last_id.is_multiple_of(WIDTH) {
        write_page(&mut route, &mut dirty, last_id, &page)?;
    }
    cancel.check()
}

fn write_page(
    route: &mut Statement<'_>,
    dirty: &mut Statement<'_>,
    last: usize,
    page: &[i64; WIDTH],
) -> Result<()> {
    let group = (last - 1) / WIDTH;
    if route.execute(params![group, routes::encode(page), last])? != 1 {
        return Err(Error::operation("missing initial dictionary route"));
    }
    dirty.execute([group])?;
    Ok(())
}
