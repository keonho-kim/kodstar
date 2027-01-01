// Purpose: 분석 DB 생성 순서와 세대·통계·가상 테이블을 잇는 SQLite 제약.
// Pattern: Storage Schema.
// Usage: 새 분석 저장소의 초기화와 쓰기 잠금 안의 스키마 변경에 사용한다.
// Related: crates/kodstar-core/src/infrastructure/index/mod.rs, crates/kodstar-core/src/infrastructure/index/records/mod.rs.

use super::{atoms, dependencies, dictionary, ranked_terms, records, relations};
use rusqlite::{Connection, Result};

pub(super) fn create(c: &Connection) -> Result<()> {
    c.execute_batch(atoms::SCHEMA)?;
    c.execute_batch(dictionary::SCHEMA)?;
    c.execute_batch(INDEX)?;
    records::create(c)?;
    c.execute_batch(MACRO_EFFECTS)?;
    c.execute_batch(super::routes::SCHEMA)?;
    c.execute_batch(PROGRAM)?;
    c.execute_batch(ranked_terms::SCHEMA)?;
    c.execute_batch(ranked_terms::INSERT_TRIGGER)?;
    c.execute_batch(dependencies::SCHEMA)?;
    c.execute_batch(relations::SCHEMA)?;
    c.execute_batch(super::links::SCHEMA)?;
    c.execute_batch(super::links::VIEWS)?;
    Ok(())
}

pub(super) const MACRO_EFFECTS: &str = "CREATE TABLE macro_effects (
    fact INTEGER PRIMARY KEY REFERENCES facts_rows(id) ON DELETE CASCADE,
    payload TEXT NOT NULL CHECK(length(payload)<=4096)
);";

pub(super) const PROGRAM: &str = "
CREATE TABLE contract_targets(
 name TEXT NOT NULL, file_id INTEGER NOT NULL, local_id INTEGER NOT NULL,
 PRIMARY KEY(name,file_id,local_id),
 FOREIGN KEY(file_id,local_id) REFERENCES symbols_rows(file_id,local_id) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED
) WITHOUT ROWID;
CREATE INDEX contract_file ON contract_targets(file_id,local_id);
CREATE TABLE program_ir (
 file_id INTEGER NOT NULL, local_id INTEGER NOT NULL, body BLOB NOT NULL,
 PRIMARY KEY(file_id,local_id),
 FOREIGN KEY(file_id,local_id) REFERENCES scopes(file_id,local_id) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE TABLE function_summary(
 id INTEGER PRIMARY KEY REFERENCES symbols_rows(id) ON DELETE CASCADE,
 outputs BLOB NOT NULL
);";

const INDEX: &str = r#"CREATE TABLE metadata (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    root BLOB NOT NULL,
    generation INTEGER NOT NULL DEFAULT 0 CHECK (generation >= 0),
    config_hash TEXT NOT NULL DEFAULT '',
    indexed_at INTEGER NOT NULL DEFAULT 0,
    last_update TEXT NOT NULL DEFAULT 'not_built',
    last_error TEXT,
    source_token TEXT,
    root_identity TEXT,
    engine_version TEXT NOT NULL,
    extraction_version INTEGER NOT NULL,
    relation_registry_version INTEGER NOT NULL
);

CREATE TABLE coverage (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    generation INTEGER NOT NULL,
    scanned_files INTEGER NOT NULL,
    analyzed_files INTEGER NOT NULL,
    skipped_files INTEGER NOT NULL,
    unsupported_files INTEGER NOT NULL,
    source_bytes INTEGER NOT NULL,
    symbols INTEGER NOT NULL,
    relationships INTEGER NOT NULL,
    unresolved INTEGER NOT NULL
);
INSERT INTO coverage VALUES(1,0,0,0,0,0,0,0,0,0);

CREATE TABLE scopes (
    file_id INTEGER NOT NULL REFERENCES files_rows(id) ON DELETE CASCADE,
    local_id INTEGER NOT NULL,
    parent INTEGER,
    start_byte INTEGER NOT NULL,
    end_byte INTEGER NOT NULL CHECK (end_byte >= start_byte),
    PRIMARY KEY (file_id, local_id),
    FOREIGN KEY (file_id, parent) REFERENCES scopes(file_id, local_id)
) WITHOUT ROWID;

CREATE TABLE symbol_aliases (
    symbol_id INTEGER PRIMARY KEY REFERENCES symbols_rows(id) ON DELETE CASCADE,
    canonical_id INTEGER NOT NULL REFERENCES symbols_rows(id) ON DELETE CASCADE,
    CHECK(symbol_id<>canonical_id)
);
CREATE INDEX symbol_aliases_canonical ON symbol_aliases(canonical_id,symbol_id);
CREATE VIEW symbol_identities AS
    SELECT symbol_id,canonical_id FROM symbol_aliases
    UNION ALL SELECT s.id,s.id FROM symbols s
    WHERE NOT EXISTS(SELECT 1 FROM symbol_aliases a WHERE a.symbol_id=s.id);

CREATE VIEW fact_lookups AS
    SELECT j.first AS fact_id,b.key_id,j.second AS found
    FROM lookup_blocks b,kodstar_posting_rows(b.payload,b.count) j;
CREATE VIEW lookup_dependencies AS
    SELECT d.fact_id,k.kind,k.lookup_key,d.found
    FROM fact_lookups d JOIN lookup_keys k ON k.id=d.key_id;

CREATE TABLE diagnostics (
    id INTEGER PRIMARY KEY,
    file_id INTEGER REFERENCES files_rows(id) ON DELETE CASCADE,
    code TEXT NOT NULL,
    message TEXT NOT NULL,
    line INTEGER
);

"#;

diesel::table! {
    metadata (singleton) {
        singleton -> Integer,
        root -> Binary,
        generation -> BigInt,
        config_hash -> Text,
        indexed_at -> BigInt,
        last_update -> Text,
        last_error -> Nullable<Text>,
        source_token -> Nullable<Text>,
        root_identity -> Nullable<Text>,
        engine_version -> Text,
        extraction_version -> BigInt,
        relation_registry_version -> BigInt,
    }
}

diesel::table! {
    coverage (singleton) {
        singleton -> Integer,
        generation -> BigInt,
        scanned_files -> BigInt,
        analyzed_files -> BigInt,
        skipped_files -> BigInt,
        unsupported_files -> BigInt,
        source_bytes -> BigInt,
        symbols -> BigInt,
        relationships -> BigInt,
        unresolved -> BigInt,
    }
}
diesel::table! {
    diagnostics (id) {
        id -> BigInt,
        file_id -> Nullable<BigInt>,
        code -> Text,
        message -> Text,
        line -> Nullable<BigInt>,
    }
}
diesel::allow_tables_to_appear_in_same_query!(metadata, coverage, diagnostics);
