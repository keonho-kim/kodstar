// Purpose: SQLite 연결 설정과 저장 형식·공개 세대의 유효성 검사.
// Pattern: Storage Adapter.
// Usage: 분석·조회 실행이 connection을 열고 빌림.
// Related: crates/kodstar-core/src/infrastructure/index/schema.rs, crates/kodstar-core/src/infrastructure/index/write.rs.

//! SQLite resource ownership. Writers publish facts and relationships in one transaction.

pub(crate) mod adjacency;
pub(crate) mod append_reuse;
pub(crate) mod atoms;
pub(crate) mod body_reuse;
pub(crate) mod cached;
pub(crate) mod dependencies;
pub(crate) mod dictionary;
mod display_path;
mod fact_statements;
pub(crate) mod facts;
pub(crate) mod failures;
pub(crate) mod fixed;
pub(crate) mod idle;
pub(crate) mod inert_inputs;
pub(crate) mod invalidation;
pub(crate) mod links;
pub(crate) mod metadata;

mod packed;
pub(crate) mod previous;
pub(crate) mod ranked_terms;
pub(crate) mod reader;
pub(crate) mod records;
pub(crate) mod relations;
pub(crate) mod runtime;
mod schema;
pub(crate) mod snapshot;
pub(crate) mod statistics;
pub(crate) mod write;

use std::path::Path;

use rusqlite::{Connection, OpenFlags};

use crate::domain::diagnostics::{Error, Result};
use crate::infrastructure::cache::paths::path_bytes;

pub(crate) const STORAGE_VERSION: u32 = 22;
pub(crate) const EXTRACTION_VERSION: u32 = 65;
const APPLICATION_ID: u32 = 0x4b535441;

pub(crate) fn open(
    path: &Path,
    root: &Path,
    writable: bool,
    cache_bytes: usize,
) -> Result<Connection> {
    if !writable && !path.is_file() {
        return Err(Error::not_found("no index found; run kodstar init first"));
    }
    if path
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.file_type().is_symlink())
    {
        return Err(Error::operation("refusing symlink index database"));
    }
    let flags = if writable {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut connection = Connection::open_with_flags(path, flags)
        .map_err(|error| Error::caused_by(format!("open index {}", path.display()), error))?;
    configure(&mut connection, writable, cache_bytes)?;
    let version: u32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let application: u32 =
        connection.pragma_query_value(None, "application_id", |row| row.get(0))?;
    if writable && version == 0 && application == 0 {
        let existing: i64 = connection.query_row(
            "SELECT COUNT(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
            [],
            |row| row.get(0),
        )?;
        if existing != 0 {
            return Err(Error::operation(
                "unrecognized database in cache; refusing to modify it",
            ));
        }
        // Larger pages reduce seeks and WAL frame overhead on fresh indexes.
        // Existing databases retain their page size.
        connection.pragma_update(None, "page_size", 8192)?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        let transaction = connection.transaction()?;
        schema::create(&transaction)?;
        metadata::initialize(&transaction, &path_bytes(root))?;
        transaction.pragma_update(None, "application_id", APPLICATION_ID)?;
        transaction.pragma_update(None, "user_version", STORAGE_VERSION)?;
        transaction.commit()?;
    } else if version != STORAGE_VERSION || application != APPLICATION_ID {
        return Err(Error::operation(format!(
            "incompatible index storage version {version}; explicitly clean this cache and run kodstar init"
        )));
    }
    let stored = metadata::root(&connection)?;
    if stored != path_bytes(root) {
        return Err(Error::operation(
            "index root does not match the selected project",
        ));
    }
    if writable {
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "synchronous", "FULL")?;
    }
    Ok(connection)
}

/// Install tracking before the first mutation. Repeated watch scans share the connection.
pub(crate) fn prepare_write(connection: &Connection) -> Result<()> {
    // A group cursor advances by page ID, independently of the file. The
    // (group, file, id) index otherwise sorts all remaining files on every step.
    connection
        .execute_batch("CREATE INDEX IF NOT EXISTS lookup_pages_seek ON lookup_pages(group_id)")?;
    packed::prepare_changes(connection)?;
    connection.execute_batch(
            "CREATE TEMP TRIGGER IF NOT EXISTS dictionary_retire_lookup BEFORE DELETE ON main.lookup_pages BEGIN
                INSERT OR IGNORE INTO dictionary_retirements SELECT first FROM kodstar_lookup_page_keys(OLD.payload,OLD.group_id*128+OLD.count-1);
            END;
            CREATE TEMP TRIGGER IF NOT EXISTS dictionary_retire_lookup_update BEFORE UPDATE OF payload ON main.lookup_pages WHEN OLD.payload<>NEW.payload BEGIN
                INSERT OR IGNORE INTO dictionary_retirements
                    SELECT first FROM kodstar_lookup_page_keys(OLD.payload,OLD.group_id*128+OLD.count-1)
                    EXCEPT SELECT first FROM kodstar_lookup_page_keys(NEW.payload,NEW.group_id*128+NEW.count-1);
            END;",
    )?;
    Ok(())
}

pub(crate) fn require_committed(connection: &Connection) -> Result<(i64, u64, u32)> {
    let metadata = metadata::revision(connection)?;
    if metadata.0 == 0 {
        return Err(Error::not_found(
            "no completed index found; run kodstar init first",
        ));
    }
    Ok(metadata)
}

fn configure(connection: &mut Connection, writable: bool, cache_bytes: usize) -> Result<()> {
    runtime::bind_wait(connection)?;
    // The snapshot reader needs sqlite_dbpage SELECT, never page writes.
    connection.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    // Indexed lookups change keys on every row. Keep their plans stable across
    // rebindings, including SQL run by virtual-table cursors on this handle.
    connection.set_db_config(
        rusqlite::config::DbConfig::SQLITE_DBCONFIG_ENABLE_QPSG,
        true,
    )?;
    connection.pragma_update(None, "foreign_keys", true)?;
    connection.pragma_update(None, "trusted_schema", false)?;
    connection.pragma_update(None, "temp_store", "FILE")?;
    display_path::register(connection)?;
    atoms::register(connection)?;
    dependencies::register(connection)?;
    packed::register_modules(connection)?;
    // Compact rows and disk staging share the budget with prepared lookups and block codecs.
    let page_cache_bytes = if writable {
        cache_bytes.div_ceil(4)
    } else {
        cache_bytes
    };
    let cache_kib = i64::try_from(page_cache_bytes.div_ceil(1024))
        .map_err(|_| Error::argument("DB cache budget is too large"))?;
    let temporary_kib = cache_kib / 4;
    connection.pragma_update(Some("main"), "cache_size", -(cache_kib - temporary_kib))?;
    connection.pragma_update(Some("temp"), "cache_size", -temporary_kib)?;
    Ok(())
}
