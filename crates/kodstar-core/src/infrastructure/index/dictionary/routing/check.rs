// Purpose: 갱신된 사전 경로가 실제 조회 의존성을 모두 유효한 블록에 연결하는지 검증.
// Pattern: Streaming Validation.
// Usage: routing::collect가 빈 페이지 회수 직전에 호출.
// Related: crates/kodstar-core/src/infrastructure/index/dictionary/routing/mod.rs, crates/kodstar-core/src/infrastructure/index/dependencies/pages/mod.rs.

use super::codec;
use crate::infrastructure::index::dependencies::pages;
use rusqlite::{Connection, Result};

pub(super) fn live_keys(c: &Connection) -> Result<()> {
    let mut groups = c.prepare(
        "SELECT r.id,r.payload FROM dictionary_dirty_routes d
         CROSS JOIN dictionary_routes r ON r.id=d.id",
    )?;
    let mut lookup = c.prepare("SELECT count,payload FROM lookup_pages WHERE group_id=?1")?;
    let mut exists = c.prepare("SELECT EXISTS(SELECT 1 FROM dictionary_blocks WHERE id=?1)")?;
    let mut dirty = groups.query([])?;
    while let Some(row) = dirty.next()? {
        let group: i64 = row.get(0)?;
        let routes = codec::decode(row.get_ref(1)?.as_blob()?)?;
        let mut used = [false; codec::WIDTH];
        let mut rows = lookup.query([group])?;
        while let Some(page) = rows.next()? {
            pages::visit_keys(group, page.get(0)?, page.get_ref(1)?.as_blob()?, |key| {
                used[((key - 1) % codec::WIDTH as i64) as usize] = true;
                Ok(())
            })?;
        }
        // Dense ranges usually share a block. Validate each live run once,
        // without imposing a dense-ID requirement on incremental dictionaries.
        let mut previous = 0;
        for (block, live) in routes.into_iter().zip(used) {
            if live
                && (block == 0
                    || block != previous && !exists.query_row([block], |r| r.get::<_, bool>(0))?)
            {
                return Err(rusqlite::Error::ModuleError(
                    "live lookup lost its dictionary route".into(),
                ));
            }
            if live {
                previous = block;
            }
        }
    }
    Ok(())
}
