// Purpose: 영구 이력의 Diesel 테이블 매핑과 SQLite 저장 제약을 한곳에서 정의한다.
// Pattern: Storage Schema.
// Usage: 저장소 생성·형식 전환과 이력 조회가 공유한다.
// Related: crates/kodstar-core/src/infrastructure/history/mod.rs, crates/kodstar-core/src/infrastructure/history/catalog.rs.

diesel::table! {
    repository (singleton) {
        singleton -> Integer,
        identity -> Text,
        current_branch -> Text,
    }
}
diesel::table! {
    branches (name) {
        name -> Text,
        checkpoint -> Nullable<BigInt>,
    }
}
diesel::table! {
    checkpoints (id) {
        id -> BigInt,
        parent -> Nullable<BigInt>,
        created_at -> BigInt,
        changed_files -> BigInt,
        tracked_files -> BigInt,
    }
}
diesel::table! {
    names (name) {
        name -> Text,
        checkpoint -> BigInt,
    }
}
diesel::table! {
    working (path) {
        path -> Binary,
        blob -> BigInt,
        mode -> Integer,
        kind -> Text,
        size -> BigInt,
        modified -> Text,
        changed -> Text,
    }
}
diesel::allow_tables_to_appear_in_same_query!(repository, branches);

pub(super) const REPOSITORY: &str = r#"CREATE TABLE repository(singleton INTEGER PRIMARY KEY CHECK(singleton=1), identity TEXT NOT NULL, current_branch TEXT NOT NULL);
CREATE TABLE checkpoints(id INTEGER PRIMARY KEY, parent INTEGER REFERENCES checkpoints(id), created_at INTEGER NOT NULL, changed_files INTEGER NOT NULL, tracked_files INTEGER NOT NULL);
CREATE TABLE branches(name TEXT PRIMARY KEY, checkpoint INTEGER REFERENCES checkpoints(id));
CREATE TABLE names(name TEXT PRIMARY KEY, checkpoint INTEGER NOT NULL UNIQUE REFERENCES checkpoints(id));
CREATE TABLE blobs(id INTEGER PRIMARY KEY, hash BLOB NOT NULL UNIQUE CHECK(length(hash)=32), size INTEGER NOT NULL DEFAULT 0);
CREATE TABLE working(path BLOB PRIMARY KEY, blob INTEGER NOT NULL REFERENCES blobs(id), mode INTEGER NOT NULL, kind TEXT NOT NULL, size INTEGER NOT NULL, modified TEXT NOT NULL, changed TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE checkout(singleton INTEGER PRIMARY KEY CHECK(singleton=1), target INTEGER NOT NULL REFERENCES checkpoints(id), branch TEXT, path BLOB);
CREATE TABLE checkout_files(path BLOB PRIMARY KEY, before_blob INTEGER, before_mode INTEGER, before_kind TEXT, after_blob INTEGER, after_mode INTEGER, after_kind TEXT, done INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID;
INSERT INTO repository VALUES(1,'','main');
INSERT INTO branches VALUES('main',NULL);"#;

pub(super) const ENTRIES: &str = r#"CREATE TABLE paths(id INTEGER PRIMARY KEY,value BLOB NOT NULL UNIQUE CHECK(length(value)>0));
CREATE TABLE entry_rows(
 checkpoint INTEGER NOT NULL REFERENCES checkpoints(id),path INTEGER NOT NULL REFERENCES paths(id),
 blob INTEGER REFERENCES blobs(id),attributes INTEGER NOT NULL CHECK(attributes BETWEEN 0 AND 1023),
 before_blob INTEGER REFERENCES blobs(id),before_attributes INTEGER CHECK(before_attributes BETWEEN 0 AND 1023),
 PRIMARY KEY(checkpoint,path),CHECK((before_blob IS NULL)=(before_attributes IS NULL))
) WITHOUT ROWID;
CREATE INDEX entry_rows_path ON entry_rows(path,checkpoint);
CREATE VIEW entries AS SELECT e.checkpoint,p.value AS path,e.blob,e.attributes&511 AS mode,
 CASE WHEN e.attributes&512 THEN 'symlink' ELSE 'file' END AS kind FROM entry_rows e JOIN paths p ON p.id=e.path;
CREATE TRIGGER entries_insert INSTEAD OF INSERT ON entries BEGIN
 SELECT CASE WHEN NEW.kind NOT IN ('file','symlink') OR NEW.mode NOT BETWEEN 0 AND 511 THEN RAISE(ABORT,'invalid history file attributes') END;
 INSERT OR IGNORE INTO paths(value) VALUES(NEW.path);
 INSERT INTO entry_rows(checkpoint,path,blob,attributes,before_blob,before_attributes)
 SELECT NEW.checkpoint,p.id,NEW.blob,NEW.mode|(CASE WHEN NEW.kind='symlink' THEN 512 ELSE 0 END),w.blob,
   CASE WHEN w.blob IS NULL THEN NULL ELSE w.mode|(CASE WHEN w.kind='symlink' THEN 512 ELSE 0 END) END
 FROM paths p LEFT JOIN working w ON w.path=p.value WHERE p.value=NEW.path;
END;"#;

diesel::table! {
    checkout (singleton) {
        singleton -> Integer,
        target -> BigInt,
        branch -> Nullable<Text>,
        path -> Nullable<Binary>,
    }
}
diesel::table! {
    checkout_files (path) {
        path -> Binary,
        before_blob -> Nullable<BigInt>,
        before_mode -> Nullable<BigInt>,
        before_kind -> Nullable<Text>,
        after_blob -> Nullable<BigInt>,
        after_mode -> Nullable<BigInt>,
        after_kind -> Nullable<Text>,
        done -> Bool,
    }
}
diesel::table! {
    blobs (id) {
        id -> BigInt,
        hash -> Binary,
        size -> BigInt,
    }
}
