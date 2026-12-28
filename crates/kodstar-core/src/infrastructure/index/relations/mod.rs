// Purpose: 관계 압축 블록의 검색·원자적 변경과 행 ID 보존.
// Pattern: Storage Adapter.
// Usage: resolver publication과 SQLite virtual table의 쓰기 callback이 호출.
// Related: crates/kodstar-core/src/infrastructure/index/relations/codec.rs.

mod addresses;
mod batch;
pub(crate) mod bulk;
mod codec;
pub(super) mod decode;
mod groups;
mod merge;
pub(super) mod prior;
mod reader;
pub(in crate::infrastructure::index) mod routing;
mod row;
pub(crate) use reader::Reader;
mod sets;
mod writer;
pub(crate) use row::Relation;
use writer::Writer;
mod mutation;
mod publication;
mod reconcile;
mod removal;
pub(crate) use mutation::{clear_all, clear_bodies, remove_targets};
mod verification;
pub(crate) use removal::partial;
pub(crate) use verification::verify;
#[cfg(test)]
mod tests;
pub(crate) use publication::{publish, publish_full};

use super::packed::{Filter, Rows, codec::invalid};
use rusqlite::{Connection, OptionalExtension, Result, params, types::Value};

// Share the exact DDL between new databases and the transactional bulk loader.
// Never recreate a trigger by executing SQL read from a cache file.
macro_rules! insert_trigger {
    (routes) => {
        r#"CREATE TRIGGER relation_routes_insert_block AFTER INSERT ON relation_blocks BEGIN
    INSERT INTO relation_route_pages(kind,entity,page,payload)
        SELECT first,second,(NEW.id-1)/kodstar_relation_width(),
            kodstar_relation_page(X'',(NEW.id-1)%kodstar_relation_width(),1)
        FROM kodstar_relation_pair_rows(NEW.routes,0) WHERE 1
        ON CONFLICT(kind,entity,page) DO UPDATE SET payload=kodstar_relation_page(relation_route_pages.payload,(NEW.id-1)%kodstar_relation_width(),1);
END;"#
    };
    (guard) => {
        r#"CREATE TRIGGER relation_sets_insert_guard BEFORE INSERT ON relation_blocks BEGIN
    SELECT CASE WHEN EXISTS(SELECT first FROM kodstar_relation_set_rows(NEW.payload,NEW.count) EXCEPT SELECT id FROM relation_sets) THEN RAISE(ABORT,'missing relationship target set') END;
END;"#
    };
    (refs) => {
        r#"CREATE TRIGGER relation_sets_insert AFTER INSERT ON relation_blocks BEGIN
    UPDATE relation_sets SET refs=refs+1 WHERE id IN (SELECT first FROM kodstar_relation_set_rows(NEW.payload,NEW.count));
END;"#
    };
}

const INSERT_TRIGGERS: [(&str, &str); 3] = [
    ("relation_sets_insert_guard", insert_trigger!(guard)),
    ("relation_sets_insert", insert_trigger!(refs)),
    ("relation_routes_insert_block", insert_trigger!(routes)),
];

pub(crate) const SCHEMA: &str = concat!(
    r#"CREATE TABLE relation_texts(id INTEGER PRIMARY KEY,value TEXT NOT NULL UNIQUE);
CREATE TABLE relation_blocks(id INTEGER PRIMARY KEY,file_id INTEGER NOT NULL REFERENCES files_rows(id) ON DELETE CASCADE,source_id INTEGER NOT NULL REFERENCES symbols_rows(id) ON DELETE CASCADE,count INTEGER NOT NULL CHECK(count BETWEEN 1 AND 128),payload BLOB NOT NULL,routes BLOB NOT NULL);
CREATE INDEX relation_blocks_file ON relation_blocks(file_id);
CREATE INDEX relation_blocks_source ON relation_blocks(source_id,file_id);
CREATE TABLE relation_id_ranges(first INTEGER PRIMARY KEY CHECK(first>0),last INTEGER NOT NULL CHECK(last>=first AND last-first<128),block INTEGER NOT NULL REFERENCES relation_blocks(id) ON DELETE CASCADE);
CREATE INDEX relation_ids_block ON relation_id_ranges(block);
CREATE TRIGGER relation_id_overlap BEFORE INSERT ON relation_id_ranges BEGIN
    SELECT CASE WHEN EXISTS(SELECT 1 FROM relation_id_ranges WHERE first=(SELECT first FROM relation_id_ranges WHERE first<=NEW.last ORDER BY first DESC LIMIT 1)
      AND last>=NEW.first AND NOT(first=NEW.first AND last=NEW.last AND block=NEW.block)) THEN RAISE(ABORT,'overlapping relationship IDs') END;
END;
CREATE TRIGGER relation_id_update_overlap BEFORE UPDATE OF first,last ON relation_id_ranges BEGIN
    SELECT CASE WHEN EXISTS(SELECT 1 FROM relation_id_ranges WHERE first=(SELECT first FROM relation_id_ranges WHERE first<=NEW.last AND first<>OLD.first ORDER BY first DESC LIMIT 1)
      AND last>=NEW.first) THEN RAISE(ABORT,'overlapping relationship IDs') END;
END;
CREATE VIEW relation_ids AS WITH RECURSIVE expanded(id,last,block) AS (
    SELECT first,last,block FROM relation_id_ranges WHERE first>0 AND typeof(last)='integer' AND last>=first AND last-first<128 UNION ALL
    SELECT id+1,last,block FROM expanded WHERE id<last) SELECT id,block FROM expanded;
CREATE VIRTUAL TABLE relationship_rows USING kodstar_relations;
CREATE VIEW relationships AS SELECT r.id,r.fact_id,r.source_id,r.target_id,r.external_key,r.resolution,
    (SELECT value FROM relation_texts WHERE id=r.rule_id) AS rule,
    (SELECT value FROM relation_texts WHERE id=r.reason_id) AS reason FROM relationship_rows r;
CREATE TRIGGER relationship_insert INSTEAD OF INSERT ON relationships BEGIN
    INSERT OR IGNORE INTO relation_texts(value) VALUES(NEW.rule);
    INSERT OR IGNORE INTO relation_texts(value) SELECT NEW.reason WHERE NEW.reason IS NOT NULL;
    INSERT INTO relationship_rows(id,fact_id,source_id,target_id,external_key,resolution,rule_id,reason_id)
    VALUES(NEW.id,NEW.fact_id,NEW.source_id,NEW.target_id,NEW.external_key,NEW.resolution,
        (SELECT id FROM relation_texts WHERE value=NEW.rule),(SELECT id FROM relation_texts WHERE value=NEW.reason));
END;
CREATE TRIGGER relation_fact_delete BEFORE DELETE ON facts_rows WHEN EXISTS(SELECT 1 FROM relation_routes WHERE kind=1 AND entity=OLD.id) BEGIN DELETE FROM relationship_rows WHERE fact_id=OLD.id; END;
CREATE TRIGGER relation_target_delete BEFORE DELETE ON symbols_rows WHEN EXISTS(SELECT 1 FROM relation_routes WHERE kind=3 AND entity=OLD.id) BEGIN DELETE FROM relationship_rows WHERE target_id=OLD.id; END;"#,
    r#"CREATE TABLE relation_sets(id INTEGER PRIMARY KEY,digest BLOB NOT NULL UNIQUE CHECK(length(digest)=32),count INTEGER NOT NULL CHECK(count BETWEEN 1 AND 128),payload BLOB NOT NULL,refs INTEGER NOT NULL CHECK(refs>=0));
"#,
    insert_trigger!(guard),
    r#"
CREATE TRIGGER relation_sets_update_guard BEFORE UPDATE OF payload,count ON relation_blocks BEGIN
    SELECT CASE WHEN EXISTS(SELECT first FROM kodstar_relation_set_rows(NEW.payload,NEW.count) EXCEPT SELECT id FROM relation_sets) THEN RAISE(ABORT,'missing relationship target set') END;
END;
"#,
    insert_trigger!(refs),
    r#"
CREATE TRIGGER relation_sets_update AFTER UPDATE OF payload,count ON relation_blocks BEGIN
    UPDATE relation_sets SET refs=refs+1 WHERE id IN (
        SELECT first FROM kodstar_relation_set_rows(NEW.payload,NEW.count)
        EXCEPT SELECT first FROM kodstar_relation_set_rows(OLD.payload,OLD.count));
    UPDATE relation_sets SET refs=refs-1 WHERE id IN (
        SELECT first FROM kodstar_relation_set_rows(OLD.payload,OLD.count)
        EXCEPT SELECT first FROM kodstar_relation_set_rows(NEW.payload,NEW.count));
    DELETE FROM relation_sets WHERE refs=0 AND id IN (SELECT first FROM kodstar_relation_set_rows(OLD.payload,OLD.count));
END;
CREATE TRIGGER relation_sets_delete AFTER DELETE ON relation_blocks BEGIN
    UPDATE relation_sets SET refs=refs-1 WHERE id IN (SELECT first FROM kodstar_relation_set_rows(OLD.payload,OLD.count));
    DELETE FROM relation_sets WHERE refs=0 AND id IN (SELECT first FROM kodstar_relation_set_rows(OLD.payload,OLD.count));
END;"#,
    r#"CREATE TABLE relation_route_pages(kind INTEGER NOT NULL CHECK(kind IN (1,3,6)),entity INTEGER NOT NULL CHECK(entity>0),page INTEGER NOT NULL CHECK(page>=0),payload BLOB NOT NULL CHECK(length(payload)>0),PRIMARY KEY(kind,entity,page)) WITHOUT ROWID;
CREATE VIEW relation_routes AS SELECT p.kind,p.entity,j.first AS block
    FROM relation_route_pages p,kodstar_relation_posting_rows(p.payload,p.page) j;

CREATE TRIGGER relation_routes_delete INSTEAD OF DELETE ON relation_routes BEGIN
    DELETE FROM relation_route_pages WHERE kind=OLD.kind AND entity=OLD.entity AND page=(OLD.block-1)/kodstar_relation_width()
        AND payload=kodstar_relation_page(X'',(OLD.block-1)%kodstar_relation_width(),1);
    UPDATE relation_route_pages SET payload=kodstar_relation_page(payload,(OLD.block-1)%kodstar_relation_width(),0)
        WHERE kind=OLD.kind AND entity=OLD.entity AND page=(OLD.block-1)/kodstar_relation_width();
END;

"#,
    insert_trigger!(routes),
    r#"

CREATE TRIGGER relation_routes_update_block AFTER UPDATE OF routes ON relation_blocks WHEN OLD.routes<>NEW.routes BEGIN
    -- Scalar leading-key filters prevent a vector-IN full scan in bundled SQLite.
    DELETE FROM relation_route_pages WHERE page=(OLD.id-1)/kodstar_relation_width()
        AND kind IN (1,3,6) AND entity IN (SELECT second FROM kodstar_relation_pair_rows(OLD.routes,0))
        AND payload=kodstar_relation_page(X'',(OLD.id-1)%kodstar_relation_width(),1)
        AND (kind,entity) IN (
            SELECT first,second FROM kodstar_relation_pair_rows(OLD.routes,0)
            EXCEPT SELECT first,second FROM kodstar_relation_pair_rows(NEW.routes,0));
    UPDATE relation_route_pages SET payload=kodstar_relation_page(payload,(OLD.id-1)%kodstar_relation_width(),0)
        WHERE page=(OLD.id-1)/kodstar_relation_width()
        AND kind IN (1,3,6) AND entity IN (SELECT second FROM kodstar_relation_pair_rows(OLD.routes,0))
        AND (kind,entity) IN (
            SELECT first,second FROM kodstar_relation_pair_rows(OLD.routes,0)
            EXCEPT SELECT first,second FROM kodstar_relation_pair_rows(NEW.routes,0));
    INSERT INTO relation_route_pages(kind,entity,page,payload)
        SELECT first,second,(NEW.id-1)/kodstar_relation_width(),
            kodstar_relation_page(X'',(NEW.id-1)%kodstar_relation_width(),1)
        FROM kodstar_relation_pair_rows(NEW.routes,0) WHERE (first,second) NOT IN (
            SELECT first,second FROM kodstar_relation_pair_rows(OLD.routes,0))
        ON CONFLICT(kind,entity,page) DO UPDATE SET payload=kodstar_relation_page(relation_route_pages.payload,(NEW.id-1)%kodstar_relation_width(),1);
END;

CREATE TRIGGER relation_routes_delete_block BEFORE DELETE ON relation_blocks WHEN EXISTS(SELECT 1 FROM relation_route_pages) BEGIN
    DELETE FROM relation_route_pages WHERE page=(OLD.id-1)/kodstar_relation_width()
        AND kind IN (1,3,6) AND entity IN (SELECT second FROM kodstar_relation_pair_rows(OLD.routes,0))
        AND payload=kodstar_relation_page(X'',(OLD.id-1)%kodstar_relation_width(),1)
        AND (kind,entity) IN (
            SELECT first,second FROM kodstar_relation_pair_rows(OLD.routes,0));
    UPDATE relation_route_pages SET payload=kodstar_relation_page(payload,(OLD.id-1)%kodstar_relation_width(),0)
        WHERE page=(OLD.id-1)/kodstar_relation_width()
        AND kind IN (1,3,6) AND entity IN (SELECT second FROM kodstar_relation_pair_rows(OLD.routes,0))
        AND (kind,entity) IN (
            SELECT first,second FROM kodstar_relation_pair_rows(OLD.routes,0));
END;"#
);

pub(super) fn register(c: &Connection) -> Result<()> {
    sets::register(c)?;
    routing::register(c)
}

pub(super) fn scan(
    c: &Connection,
    after: i64,
    filters: &[Filter],
    routes: &mut routing::Cursor,
    columns: u64,
) -> Result<Option<(i64, Rows)>> {
    let find = |col| filters.iter().find(|(k, _)| *k == col).map(|(_, v)| v);
    let block = if let Some(id) = find(0) {
        // An exact ID maps to at most one block, including for a miss in that block.
        if after != 0 {
            return Ok(None);
        }
        addresses::find(c, id, after)?
    } else if let Some(value) = find(1) {
        routes.next(c, 1, value, after)?
    } else if let Some(source) = find(2) {
        super::packed::statements::row(
            c,
            "SELECT id FROM relation_blocks WHERE source_id=?1 AND id>?2 ORDER BY id LIMIT 1",
            params![source, after],
            |r| r.get(0),
        )
        .optional()?
    } else if let Some(value) = find(3) {
        routes.next(c, 3, value, after)?
    } else if let Some(value) = find(6) {
        routes.next(c, 6, value, after)?
    } else {
        super::packed::statements::row(
            c,
            "SELECT id FROM relation_blocks WHERE id>?1 ORDER BY id LIMIT 1",
            [after],
            |r| r.get(0),
        )
        .optional()?
    };
    block
        .map(|id| {
            let (_, source, count, bytes) = block_data(c, id)?;
            Ok((
                id,
                Rows::Relations(codec::project(c, &bytes, count, source, filters, columns)?),
            ))
        })
        .transpose()
}

fn block_data(c: &Connection, id: i64) -> Result<(i64, i64, usize, Vec<u8>)> {
    super::packed::statements::row(
        c,
        "SELECT file_id,source_id,count,payload FROM relation_blocks WHERE id=?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )
}

fn load(c: &Connection, id: i64) -> Result<(i64, i64, Vec<Relation>)> {
    let (file, source, count, bytes) = block_data(c, id)?;
    Ok((file, source, codec::decode(c, &bytes, count, source)?))
}

fn store(c: &Connection, block: i64, file: i64, source: i64, rows: &[Relation]) -> Result<i64> {
    Writer::new(c)?.store(block, file, source, rows)
}

pub(super) fn remove(c: &Connection, id: i64) -> Result<()> {
    let block = addresses::find(c, &Value::Integer(id), 0)?;
    if let Some(block) = block {
        let (file, source, mut rows) = load(c, block)?;
        rows.retain(|r| r.id != id);
        store(c, block, file, source, &rows)?;
    }
    Ok(())
}

pub(super) fn insert(c: &Connection, mut values: Vec<Value>) -> Result<i64> {
    if values.len() != 8 {
        return Err(invalid());
    }
    if values[0] == Value::Null {
        let next: i64 = c.query_row(prior::MAX_ID, [], |r| r.get(0))?;
        values[0] = Value::Integer(next.checked_add(1).ok_or_else(invalid)?);
    }
    let row = Relation::from_values(values)?;
    let (id, source) = (row.id, row.source);
    let file: i64 = c.query_row("SELECT file_id FROM facts WHERE id=?1", [row.fact], |r| {
        r.get(0)
    })?;
    for target in [Some(source), row.target].into_iter().flatten() {
        if !c.query_row(
            "SELECT EXISTS(SELECT 1 FROM symbols WHERE id=?1)",
            [target],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(invalid());
        }
    }
    for text in [Some(row.rule), row.reason].into_iter().flatten() {
        if !c.query_row(
            "SELECT EXISTS(SELECT 1 FROM relation_texts WHERE id=?1)",
            [text],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(invalid());
        }
    }
    let block:Option<i64>=c.query_row("SELECT id FROM relation_blocks WHERE file_id=?1 AND source_id=?2 AND count<128 ORDER BY id DESC LIMIT 1",params![file,source],|r|r.get(0)).optional()?;
    let mut block = block.unwrap_or(0);
    let mut rows = if block == 0 {
        Vec::new()
    } else {
        load(c, block)?.2
    };
    if !rows.is_empty()
        && rows.iter().map(Relation::owned_bytes).sum::<usize>() + row.owned_bytes() > 65536
    {
        block = 0;
        rows.clear();
    }
    rows.push(row);
    rows.sort_by_key(|r| r.id);
    store(c, block, file, source, &rows)?;
    Ok(id)
}
