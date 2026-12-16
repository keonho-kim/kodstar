// Purpose: 업그레이드 검증을 위해 일회용 DB를 이전 경로와 해시 형식으로 되돌린다.
// Pattern: Storage Schema.
// Usage: 이력 통합 테스트와 구형 저장소 단위 검사가 같은 변환을 실행한다.
// Related: crates/kodstar-core/src/infrastructure/history/maintenance/legacy/tests.rs, crates/kodstar-core/tests/cases/history_upgrade.rs.

pub const RESTORE: &str = r#"PRAGMA foreign_keys=OFF;
CREATE TEMP TABLE saved_entries AS SELECT * FROM entries;
DROP TRIGGER entries_insert;
DROP VIEW entries;
DROP TABLE entry_rows;
DROP TABLE paths;
CREATE TABLE entries(checkpoint INTEGER NOT NULL REFERENCES checkpoints(id),path BLOB NOT NULL,blob INTEGER REFERENCES blobs(id),mode INTEGER NOT NULL,kind TEXT NOT NULL,PRIMARY KEY(checkpoint,path)) WITHOUT ROWID;
INSERT INTO entries SELECT * FROM saved_entries;
DROP TABLE saved_entries;
CREATE INDEX entries_path ON entries(path,checkpoint);
CREATE TABLE saved_blobs(id INTEGER PRIMARY KEY,hash TEXT UNIQUE,size INTEGER NOT NULL DEFAULT 0);
INSERT INTO saved_blobs SELECT id,lower(hex(hash)),size FROM blobs;
DROP TABLE blobs;
ALTER TABLE saved_blobs RENAME TO blobs;
PRAGMA foreign_keys=ON;"#;
