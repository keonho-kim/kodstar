// Purpose: 더 이상 소비되지 않는 사전 key를 블록 단위로 회수.
// Pattern: Bounded Garbage Collection.
// Usage: dependency publication 완료 뒤 같은 세대 transaction에서 실행.
// Related: crates/kodstar-core/src/infrastructure/index/dictionary/mod.rs.

use rusqlite::{Connection, Result};

pub(crate) fn run(c: &Connection) -> Result<()> {
    if !c.query_row(
        "SELECT EXISTS(SELECT 1 FROM dictionary_retirements)",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    c.execute_batch("CREATE TEMP TABLE dictionary_retired(id INTEGER PRIMARY KEY,block INTEGER);
        INSERT INTO dictionary_retired SELECT d.id,kodstar_route_at(p.payload,(d.id-1)%128) FROM dictionary_retirements d JOIN dictionary_routes p ON p.id=(d.id-1)/128 WHERE NOT EXISTS(SELECT 1 FROM lookup_blocks b WHERE b.key_id=d.id);
        CREATE INDEX dictionary_retired_block ON dictionary_retired(block);")?;
    remove(c)?;
    c.execute_batch("DROP TABLE dictionary_retired; DELETE FROM dictionary_retirements;")
}

fn remove(c: &Connection) -> Result<()> {
    let mut blocks =
        c.prepare("SELECT DISTINCT block FROM dictionary_retired WHERE block>0 ORDER BY block")?;
    let mut read = c.prepare("SELECT kind,count,payload FROM dictionary_blocks WHERE id=?1")?;
    let mut contains = c.prepare("SELECT EXISTS(SELECT 1 FROM dictionary_retired WHERE id=?1)")?;
    let mut delete = c.prepare("DELETE FROM dictionary_blocks WHERE id=?1")?;
    for block in blocks.query_map([], |r| r.get::<_, i64>(0))? {
        let block = block?;
        let (kind, count, bytes): (String, usize, Vec<u8>) =
            read.query_row([block], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let mut retained = Vec::new();
        let mut old = smallvec::SmallVec::<[i64; 32]>::new();
        for (id, key) in super::codec::decode(&bytes, count)? {
            old.push(id);
            if !contains.query_row([id], |r| r.get::<_, bool>(0))? {
                retained.push((id, key));
            }
        }
        if retained.is_empty() {
            super::routing::update(c, block, &old, &[])?;
            delete.execute([block])?;
        } else {
            super::store(c, block, &kind, &retained)?;
        }
    }
    Ok(())
}
