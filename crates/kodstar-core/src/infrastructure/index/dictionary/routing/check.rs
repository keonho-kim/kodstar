// Purpose: 변경된 사전 경로가 모든 소비 키를 유효한 블록에 연결하는지 검증한다.
// Pattern: Streaming Validation.
// Usage: routing::collect가 빈 페이지를 회수하기 전에 호출한다.
// Related: crates/kodstar-core/src/infrastructure/index/dictionary/routing/mod.rs, crates/kodstar-core/src/infrastructure/index/dependencies/pages/mod.rs.

use super::codec;
use crate::infrastructure::index::{dependencies::pages, packed::codec::invalid};
use rusqlite::{Connection, Result, Row, limits::Limit};

const _: () = assert!(codec::WIDTH == u128::BITS as usize);

fn keys(group: i64, page: &Row<'_>) -> Result<u128> {
    let mut mask = 0;
    pages::codec::visit(
        group,
        page.get(0)?,
        page.get_ref(1)?.as_blob()?,
        |_, key, _, _, _| {
            mask |= 1u128 << ((key - 1) % codec::WIDTH as i64);
            Ok(())
        },
    )?;
    Ok(mask)
}

// A fresh dictionary is dense, but its lookup pages are stored in file order.
// Visit them once in that order instead of seeking between files per group.
fn dense(c: &Connection) -> Result<Option<Vec<u128>>> {
    let (last, first_dirty, last_dirty, count): (i64, i64, i64, usize) = c.query_row(
        "SELECT coalesce((SELECT max(id) FROM dictionary_routes),-1),
                coalesce((SELECT min(id) FROM dictionary_dirty_routes),-1),
                coalesce((SELECT max(id) FROM dictionary_dirty_routes),-1),
                (SELECT count(*) FROM dictionary_dirty_routes)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    if count < 32 || first_dirty != 0 || last != last_dirty || last != count as i64 - 1 {
        return Ok(None);
    }
    let bytes = (c.limit(Limit::SQLITE_LIMIT_LENGTH)? as usize / 64).min(512 * 1024);
    let limit = bytes / size_of::<u128>();
    let mut used = Vec::new();
    if count > limit || used.try_reserve_exact(count).is_err() || used.capacity() > limit {
        return Ok(None);
    }
    used.resize(count, 0);
    let mut read = c.prepare("SELECT count,payload,group_id FROM lookup_pages ORDER BY id")?;
    let mut rows = read.query([])?;
    while let Some(page) = rows.next()? {
        let group: usize = page.get(2)?;
        *used.get_mut(group).ok_or_else(invalid)? |= keys(group as i64, page)?;
    }
    Ok(Some(used))
}

pub(super) fn live_keys(c: &Connection) -> Result<()> {
    let dense = dense(c)?;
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
        let mut used = if let Some(masks) = &dense {
            *masks.get(group as usize).ok_or_else(invalid)?
        } else {
            let mut used = 0;
            let mut rows = lookup.query([group])?;
            while let Some(page) = rows.next()? {
                used |= keys(group, page)?;
            }
            used
        };
        // Consecutive slots often share a block, including across unused keys.
        let mut previous = 0;
        while used != 0 {
            let block = routes[used.trailing_zeros() as usize];
            used &= used - 1;
            if block == 0
                || block != previous && !exists.query_row([block], |r| r.get::<_, bool>(0))?
            {
                return Err(rusqlite::Error::ModuleError(
                    "live lookup lost its dictionary route".into(),
                ));
            }
            previous = block;
        }
    }
    Ok(())
}
