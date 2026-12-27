// Purpose: 관계 역조회의 압축 페이지와 블록 측 검색 key 관리.
// Pattern: Paged Routing.
// Usage: writer·SQLite trigger·packed cursor·doctor가 같은 transaction을 사용.
// Related: crates/kodstar-core/src/infrastructure/index/relations/mod.rs, crates/kodstar-core/src/infrastructure/index/relations/writer.rs.

mod codec;
mod cursor;
pub(super) mod initial;
pub(in crate::infrastructure::index) use cursor::Cursor;
#[cfg(test)]
mod tests;

use super::Relation;
use crate::infrastructure::index::packed::codec as packed;
use rusqlite::{Connection, Result, functions::FunctionFlags};
use smallvec::SmallVec;

pub(super) fn encode(rows: &[Relation]) -> Result<Vec<u8>> {
    let mut pairs = SmallVec::<[(u8, i64); 32]>::new();
    for row in rows {
        row.validate()?;
        for (kind, entity) in [
            (1, Some(row.fact)),
            (3, row.target),
            (6, Some(row.rule)),
            (6, row.reason),
        ] {
            if let Some(entity) = entity {
                pairs.push((kind, entity));
            }
        }
    }
    pairs.sort_unstable();
    pairs.dedup();
    let mut bytes = Vec::with_capacity(pairs.len() + 6);
    for group in pairs.chunk_by(|a, b| a.0 == b.0) {
        packed::integer(&mut bytes, u64::from(group[0].0));
        packed::integer(&mut bytes, group.len() as u64);
        let mut previous = 0;
        for &(_, entity) in group {
            packed::integer(&mut bytes, (entity - previous) as u64);
            previous = entity;
        }
    }
    Ok(bytes)
}

pub(super) fn register(c: &Connection) -> Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8
        | FunctionFlags::SQLITE_DETERMINISTIC
        | FunctionFlags::SQLITE_INNOCUOUS;
    c.create_scalar_function("kodstar_relation_width", 0, flags, |_| Ok(codec::WIDTH))?;
    c.create_scalar_function("kodstar_relation_page", 3, flags, |ctx| {
        codec::change(ctx.get_raw(0).as_blob()?, ctx.get(1)?, ctx.get(2)?)
    })?;
    super::super::packed::expansion::register(
        c,
        c"kodstar_relation_posting_rows",
        |bytes, page| {
            codec::decode(bytes)?
                .into_iter()
                .map(|slot| Ok([codec::absolute(page, slot)?, 0]))
                .collect()
        },
    )?;
    super::super::packed::expansion::register(c, c"kodstar_relation_pair_rows", |bytes, _| {
        Ok(codec::pairs(bytes)?
            .into_iter()
            .map(|(kind, entity)| [kind, entity])
            .collect())
    })
}

pub(super) fn verify(c: &Connection) -> Result<()> {
    let mut query = c.prepare("SELECT page,payload FROM relation_route_pages")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let page = row.get(0)?;
        let values = codec::decode(row.get_ref(1)?.as_blob()?)?;
        if values.is_empty() {
            return Err(packed::invalid());
        }
        for slot in values {
            codec::absolute(page, slot)?;
        }
    }
    Ok(())
}
