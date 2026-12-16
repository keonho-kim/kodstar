// Purpose: 조회 의존성을 파일·key별 제한된 차이 정수 블록으로 저장.
// Pattern: Storage Adapter.
// Usage: resolver publication과 index 연결 초기화가 호출.
// Related: crates/kodstar-core/src/infrastructure/index/dependencies/codec.rs.

mod codec;
mod initial;
pub(crate) mod journal;
pub(in crate::infrastructure::index) mod pages;
pub(crate) use pages::{clear_all, clear_file};
mod publication;
mod read;
mod selection;
mod writer;
pub(crate) use read::{affect, affect_imports};
pub(crate) use selection::prepare_selected;
#[cfg(test)]
mod tests;

use crate::domain::diagnostics::Result;
use rusqlite::Connection;

pub(crate) fn register(connection: &Connection) -> rusqlite::Result<()> {
    super::packed::expansion::register(connection, c"kodstar_posting_rows", |bytes, count| {
        let mut rows = Vec::new();
        codec::visit(
            bytes,
            usize::try_from(count).map_err(|_| rusqlite::Error::InvalidQuery)?,
            |fact, found| {
                rows.push([fact, i64::from(found)]);
                Ok(())
            },
        )
        .map_err(|error| rusqlite::Error::UserFunctionError(Box::new(error)))?;
        Ok(rows)
    })
}

pub(crate) fn verify(connection: &Connection) -> Result<()> {
    let invalid: bool = connection.query_row(
        "SELECT EXISTS(
        SELECT 1 FROM lookup_blocks b,kodstar_posting_rows(b.payload,b.count) j
        LEFT JOIN facts f ON f.id=j.first
        WHERE f.id IS NULL OR f.file_id<>b.file_id)",
        [],
        |r| r.get(0),
    )?;
    if invalid {
        return Err(crate::domain::diagnostics::Error::operation(
            "lookup dependency references a missing or different source file",
        ));
    }
    let duplicate: bool = connection.query_row(
        "SELECT EXISTS(
        SELECT 1 FROM fact_lookups GROUP BY key_id,fact_id HAVING count(*)<>1)",
        [],
        |r| r.get(0),
    )?;
    if duplicate {
        return Err(crate::domain::diagnostics::Error::operation(
            "duplicate lookup dependency across blocks",
        ));
    }
    Ok(())
}

pub(super) const SCHEMA: &str = r#"CREATE TABLE lookup_pages(id INTEGER PRIMARY KEY CHECK(id BETWEEN 1 AND 144115188075855871),group_id INTEGER NOT NULL REFERENCES dictionary_routes(id),file_id INTEGER NOT NULL REFERENCES files_rows(id) ON DELETE CASCADE,count INTEGER NOT NULL CHECK(count BETWEEN 1 AND 64),payload BLOB NOT NULL CHECK(length(payload) BETWEEN 1 AND 65536));
CREATE INDEX lookup_pages_group ON lookup_pages(group_id,file_id,id);
CREATE INDEX lookup_pages_file ON lookup_pages(file_id,id);
CREATE VIRTUAL TABLE lookup_rows USING kodstar_lookups;
CREATE VIEW lookup_blocks AS SELECT key_id,file_id,part,count,payload,route_group FROM lookup_rows;
CREATE TRIGGER lookup_insert INSTEAD OF INSERT ON lookup_blocks BEGIN
 INSERT INTO lookup_rows(key_id,file_id,part,count,payload) VALUES(NEW.key_id,NEW.file_id,NEW.part,NEW.count,NEW.payload);
END;
CREATE TRIGGER lookup_update INSTEAD OF UPDATE ON lookup_blocks BEGIN
 UPDATE lookup_rows SET key_id=NEW.key_id,file_id=NEW.file_id,part=NEW.part,count=NEW.count,payload=NEW.payload
 WHERE route_group=OLD.route_group AND key_id=OLD.key_id AND file_id=OLD.file_id AND part=OLD.part;
END;
CREATE TRIGGER lookup_delete INSTEAD OF DELETE ON lookup_blocks BEGIN
 DELETE FROM lookup_rows WHERE route_group=OLD.route_group AND key_id=OLD.key_id AND file_id=OLD.file_id AND part=OLD.part;
END;
CREATE TRIGGER dictionary_route_referenced BEFORE DELETE ON dictionary_routes BEGIN
 SELECT CASE WHEN EXISTS(SELECT 1 FROM lookup_pages WHERE group_id=OLD.id)
 THEN RAISE(ABORT,'dictionary route is still referenced') END;
END;
CREATE TRIGGER dictionary_route_immutable BEFORE UPDATE OF id ON dictionary_routes WHEN NEW.id<>OLD.id BEGIN
 SELECT RAISE(ABORT,'dictionary route groups are immutable');
END;"#;
