// Purpose: 불변 체크포인트 쌍의 최근 그래프 비교와 근거를 원자적으로 보존.
// Pattern: Bounded Storage Adapter.
// Usage: 이력 비교가 프로젝트 cache writer 아래 읽고 게시.
// Related: crates/kodstar-core/src/application/history/graph.rs, crates/kodstar-core/src/application/history/graph/edges.rs.

use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Coverage, Error, Result},
};
use crate::infrastructure::index;
use prost::Message;
use rusqlite::{Connection, Transaction, types::ValueRef};
use std::{fs, path::Path};

const APPLICATION: u32 = 0x4b534744;
const VERSION: u32 = 2;

#[derive(serde::Deserialize, prost::Message)]
pub(super) struct Comparison {
    #[prost(int64, required, tag = "1")]
    pub generation: i64,
    #[prost(uint64, required, tag = "2")]
    pub indexed_at: u64,
    #[prost(message, optional, tag = "3")]
    pub before: Option<Coverage>,
    #[prost(message, required, tag = "4")]
    pub after: Coverage,
}

pub(super) fn open(
    directory: &Path,
    budget: usize,
    cancel: &Cancellation,
) -> Result<(Connection, u32)> {
    for name in [
        "graph-diff.sqlite",
        "graph-diff.sqlite-wal",
        "graph-diff.sqlite-shm",
    ] {
        let path = directory.join(name);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if !metadata.is_file() || metadata.file_type().is_symlink() => {
                return Err(Error::operation(
                    "graph comparison cache must be a regular file",
                ));
            }
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(Error::io("inspect graph comparison cache", &path, error));
            }
            _ => {}
        }
    }
    let mut connection = Connection::open(directory.join("graph-diff.sqlite"))?;
    crate::infrastructure::index::bind_wait(&mut connection)?;
    let version: u32 = connection.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let application: u32 = connection.pragma_query_value(None, "application_id", |r| r.get(0))?;
    if (version, application) == (0, 0) {
        let empty =
            connection.query_row("SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)", [], |r| {
                r.get::<_, bool>(0)
            })?;
        if !empty {
            return Err(Error::operation("unrecognized graph comparison cache"));
        }
        connection.pragma_update(None, "journal_mode", "WAL")?;
    } else if !matches!(version, 1 | VERSION) || application != APPLICATION {
        return Err(Error::operation(
            "incompatible graph comparison cache; run kodstar cache clean",
        ));
    }
    connection.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA cache_size=-256; PRAGMA temp_store=FILE;",
    )?;
    index::limit_reads(&connection, budget)?;
    cancel.check()?;
    Ok((connection, version))
}

pub(super) fn read(connection: &Connection, version: u32, key: &str) -> Result<Option<Comparison>> {
    if version == 0 {
        return Ok(None);
    }
    let mut query =
        connection.prepare("SELECT report FROM graph_metadata WHERE singleton=1 AND key=?1")?;
    let mut rows = query.query([key])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let report = match (version, row.get_ref(0)?) {
        (1, ValueRef::Text(bytes)) => serde_json::from_slice(bytes)
            .map_err(|e| Error::caused_by("decode graph comparison cache", e))?,
        (VERSION, ValueRef::Blob(bytes)) => {
            // Only numeric fields and two fixed-size coverage records are valid.
            if bytes.len() > 512 {
                return Err(Error::operation("oversized graph comparison report"));
            }
            let report = Comparison::decode(bytes)
                .map_err(|e| Error::caused_by("decode graph comparison cache", e))?;
            // prost accepts missing required fields as defaults. Only our exact wire
            // format is valid here, including the presence of zero-valued counters.
            if report.encode_to_vec() != bytes {
                return Err(Error::operation("invalid graph comparison report"));
            }
            report
        }
        _ => return Err(Error::operation("invalid graph comparison report format")),
    };
    Ok(Some(report))
}

pub(super) fn publish(
    transaction: &Transaction<'_>,
    version: u32,
    key: &str,
    report: &Comparison,
) -> Result<()> {
    // Create the schema and the first result together. A failed comparison leaves
    // either an empty file or the last committed report and its matching evidence.
    if version == 0 {
        transaction.execute_batch(
            "CREATE TABLE graph_metadata(singleton INTEGER PRIMARY KEY CHECK(singleton=1), key TEXT NOT NULL, report BLOB NOT NULL);
             CREATE TABLE graph_changes(kind TEXT NOT NULL,before INTEGER,after INTEGER);
             CREATE TABLE graph_evidence(
                id INTEGER PRIMARY KEY,source TEXT,path BLOB,relation TEXT,expression TEXT,
                rule TEXT,state TEXT,count INTEGER,target_path BLOB,target TEXT,external TEXT,
                start INTEGER,finish INTEGER,line INTEGER,col INTEGER,end_line INTEGER,end_col INTEGER,
                condition TEXT,type_only INTEGER
             );",
        )?;
        transaction.pragma_update(None, "application_id", APPLICATION)?;
    }
    transaction.execute(
        "INSERT OR REPLACE INTO graph_metadata VALUES(1,?1,?2)",
        rusqlite::params![key, report.encode_to_vec()],
    )?;
    // A v1 cache hit stays untouched. A new report replaces the old one atomically
    // with the evidence and the format version, even on a v1 TEXT-affinity column.
    if version != VERSION {
        transaction.pragma_update(None, "user_version", VERSION)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_publication_can_be_retried_after_rollback() -> Result<()> {
        let directory =
            tempfile::tempdir().map_err(|e| Error::caused_by("create graph fixture", e))?;
        let cancel = Cancellation::default();
        let report = Comparison {
            generation: 8,
            indexed_at: 42,
            before: None,
            after: Coverage::default(),
        };
        {
            let (mut c, version) = open(directory.path(), 32 << 20, &cancel)?;
            let tx = c.transaction()?;
            publish(&tx, version, "first", &report)?;
            tx.rollback()?;
        }
        let (mut c, version) = open(directory.path(), 32 << 20, &cancel)?;
        assert!(read(&c, version, "first")?.is_none());
        let tx = c.transaction()?;
        publish(&tx, version, "retry", &report)?;
        tx.commit()?;
        drop(c);
        let (c, version) = open(directory.path(), 32 << 20, &cancel)?;
        let saved = read(&c, version, "retry")?.expect("retry should publish a readable report");
        assert_eq!(saved.generation, 8);
        assert!(saved.before.is_none());
        Ok(())
    }

    #[test]
    fn cached_comparison_survives_rollback_and_rejects_incomplete_reports() -> Result<()> {
        let mut c = Connection::open_in_memory()?;
        c.execute_batch(
            "PRAGMA user_version=1;
             CREATE TABLE graph_metadata(singleton INTEGER PRIMARY KEY, key TEXT, report TEXT);",
        )?;
        let coverage = Coverage {
            symbols: 7,
            ..Coverage::default()
        };
        let legacy = serde_json::json!({
            "generation": 3, "indexed_at": 42, "before": null, "after": coverage
        });
        c.execute(
            "INSERT INTO graph_metadata VALUES(1,'old',?1)",
            [legacy.to_string()],
        )?;
        let mut report = read(&c, 1, "old")?.expect("saved JSON comparison");
        assert_eq!(report.after.symbols, 7);
        report.before = Some(coverage);
        report.after.symbols = 9;
        let tx = c.transaction()?;
        publish(&tx, 1, "new", &report)?;
        tx.rollback()?;
        let version = |db: &Connection| {
            db.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))
        };
        assert_eq!(version(&c)?, 1);
        assert!(read(&c, 1, "old")?.is_some());

        let tx = c.transaction()?;
        publish(&tx, 1, "new", &report)?;
        tx.commit()?;
        assert_eq!(version(&c)?, VERSION);
        let saved = read(&c, VERSION, "new")?.expect("saved comparison");
        assert_eq!(saved.before.unwrap().symbols, 7);
        assert_eq!(saved.after.symbols, 9);
        c.execute("UPDATE graph_metadata SET report=x'0803'", [])?;
        assert!(read(&c, VERSION, "new").is_err());
        Ok(())
    }
}
