// Purpose: 네 분석 record의 문자열 공유·논리 열과 물리 schema 구성.
// Pattern: Storage Projection.
// Usage: index 초기화와 문자열 무결성 검사가 같은 record 목록 사용.
// Related: crates/kodstar-core/src/infrastructure/index/records/schema.rs, crates/kodstar-core/src/infrastructure/index/records/references.rs.

pub(super) mod references;
mod schema;
use rusqlite::{Connection, Result};

pub(crate) struct Layout {
    pub name: &'static str,
    pub sql: &'static str,
    pub atoms: &'static [&'static str],
    pub indexed: &'static [&'static str],
    pub digests: &'static [&'static str],
    pub expressions: &'static [(&'static str, &'static str)],
    pub text_expressions: &'static [(&'static str, &'static str)],
    pub conflict: &'static str,
}

pub(crate) const LAYOUTS: &[Layout] = &[
    Layout {
        name: "files",
        indexed: &["language", "package", "module"],
        sql: r#"CREATE TABLE files_rows (
 id INTEGER PRIMARY KEY,path BLOB NOT NULL UNIQUE,
 language INTEGER NOT NULL,module INTEGER NOT NULL,declared_module INTEGER NOT NULL DEFAULT '',
 path_module INTEGER NOT NULL,path_package INTEGER NOT NULL,package INTEGER NOT NULL DEFAULT '',
 content_hash BLOB NOT NULL CHECK(length(content_hash)=32),
 facts_hash BLOB NOT NULL DEFAULT X'' CHECK(length(facts_hash) IN (0,32)),
 environment_hash BLOB NOT NULL DEFAULT X'' CHECK(length(environment_hash) IN (0,32)),
 size INTEGER NOT NULL CHECK(size>=0),status INTEGER NOT NULL
);
CREATE INDEX files_module ON files_rows(language,package,module);
CREATE INDEX files_status_package ON files_rows(status,package);
CREATE TRIGGER files_rows_status_insert BEFORE INSERT ON files_rows BEGIN
 SELECT CASE WHEN (SELECT value FROM atoms WHERE id=NEW.status) NOT IN ('analyzed','skipped','unsupported','auxiliary') THEN RAISE(ABORT,'invalid file status') END;
END;
CREATE TRIGGER files_rows_status_update BEFORE UPDATE OF status ON files_rows BEGIN
 SELECT CASE WHEN (SELECT value FROM atoms WHERE id=NEW.status) NOT IN ('analyzed','skipped','unsupported','auxiliary') THEN RAISE(ABORT,'invalid file status') END;
END;"#,
        atoms: &[
            "language",
            "module",
            "declared_module",
            "path_module",
            "path_package",
            "package",
            "status",
        ],
        digests: &[],
        expressions: &[("display_path", "kodstar_display_path(r.path)")],
        text_expressions: &[],
        conflict: "ON CONFLICT(path) DO UPDATE SET language=excluded.language,module=excluded.module,path_module=excluded.path_module,path_package=excluded.path_package,package=excluded.package,content_hash=excluded.content_hash,size=excluded.size,status=excluded.status",
    },
    Layout {
        name: "symbols",
        indexed: &["name_key", "qualified_name"],
        sql: r#"CREATE TABLE symbols_rows (
 id INTEGER PRIMARY KEY,file_id INTEGER NOT NULL REFERENCES files_rows(id) ON DELETE CASCADE,
 local_id INTEGER NOT NULL,scope_id INTEGER NOT NULL,
 resolved_key BLOB CHECK(resolved_key IS NULL OR (length(resolved_key)=32 AND resolved_key<>syntax_key)),
 syntax_key BLOB NOT NULL CHECK(length(syntax_key)=32),
 identity BLOB GENERATED ALWAYS AS(COALESCE(resolved_key,syntax_key)) VIRTUAL,
 name INTEGER NOT NULL,name_key INTEGER NOT NULL,
 resolved_qualified_name INTEGER CHECK(resolved_qualified_name IS NULL OR resolved_qualified_name<>syntax_qualified_name),
 syntax_qualified_name INTEGER NOT NULL,
 qualified_id INTEGER GENERATED ALWAYS AS(COALESCE(resolved_qualified_name,syntax_qualified_name)) VIRTUAL,
 resolved_kind INTEGER CHECK(resolved_kind IS NULL OR resolved_kind<>syntax_kind),syntax_kind INTEGER NOT NULL,
 kind_value INTEGER GENERATED ALWAYS AS(COALESCE(resolved_kind,syntax_kind)) VIRTUAL,
 language INTEGER NOT NULL,signature INTEGER NOT NULL,condition INTEGER,
 owner_id INTEGER REFERENCES symbols_rows(id) ON DELETE SET NULL,
 exported INTEGER NOT NULL CHECK(exported IN (0,1)),
 start_byte INTEGER NOT NULL,end_byte INTEGER NOT NULL CHECK(end_byte>=start_byte),
 line INTEGER NOT NULL CHECK(line>0),column_byte INTEGER NOT NULL CHECK(column_byte>0),
 end_line INTEGER NOT NULL CHECK(end_line>0),end_column_byte INTEGER NOT NULL CHECK(end_column_byte>0),
 UNIQUE(file_id,local_id),FOREIGN KEY(file_id,scope_id) REFERENCES scopes(file_id,local_id)
);
CREATE INDEX symbols_qualified ON symbols_rows(qualified_id,file_id);"#,
        atoms: &[
            "name",
            "name_key",
            "syntax_qualified_name",
            "resolved_qualified_name",
            "syntax_kind",
            "resolved_kind",
            "language",
            "signature",
            "condition",
        ],
        digests: &["syntax_key", "resolved_key"],
        expressions: &[
            ("logical_key", "lower(hex(r.identity))"),
            ("key_blob", "r.identity"),
            ("syntax_blob", "r.syntax_key"),
        ],
        text_expressions: &[
            ("qualified_name", "r.qualified_id"),
            ("kind", "r.kind_value"),
        ],
        conflict: "",
    },
    Layout {
        name: "bindings",
        indexed: &["name_key", "kind"],
        sql: r#"CREATE TABLE bindings_rows (
 id INTEGER PRIMARY KEY,file_id INTEGER NOT NULL REFERENCES files_rows(id) ON DELETE CASCADE,
 scope_id INTEGER NOT NULL,name INTEGER NOT NULL,name_key INTEGER NOT NULL,target_local INTEGER,
 module_name INTEGER,imported_name INTEGER,type_name INTEGER,kind INTEGER NOT NULL,
 namespace INTEGER NOT NULL DEFAULT 'any',start_byte INTEGER NOT NULL,end_byte INTEGER NOT NULL CHECK(end_byte>=start_byte),
 FOREIGN KEY(file_id,scope_id) REFERENCES scopes(file_id,local_id),
 FOREIGN KEY(file_id,target_local) REFERENCES symbols_rows(file_id,local_id)
);
CREATE TRIGGER bindings_rows_namespace_insert BEFORE INSERT ON bindings_rows BEGIN
 SELECT CASE WHEN (SELECT value FROM atoms WHERE id=NEW.namespace) NOT IN ('any','type','value','macro','function','package') THEN RAISE(ABORT,'invalid binding namespace') END;
END;
CREATE TRIGGER bindings_rows_namespace_update BEFORE UPDATE OF namespace ON bindings_rows BEGIN
 SELECT CASE WHEN (SELECT value FROM atoms WHERE id=NEW.namespace) NOT IN ('any','type','value','macro','function','package') THEN RAISE(ABORT,'invalid binding namespace') END;
END;"#,
        atoms: &[
            "name",
            "name_key",
            "module_name",
            "imported_name",
            "type_name",
            "kind",
            "namespace",
        ],
        digests: &[],
        expressions: &[],
        text_expressions: &[],
        conflict: "",
    },
    Layout {
        name: "facts",
        indexed: &["relation"],
        sql: r#"CREATE TABLE facts_rows (
 id INTEGER PRIMARY KEY,file_id INTEGER NOT NULL REFERENCES files_rows(id) ON DELETE CASCADE,
 source_id INTEGER NOT NULL REFERENCES symbols_rows(id) ON DELETE CASCADE,scope_id INTEGER NOT NULL,
 expression INTEGER NOT NULL,relation INTEGER NOT NULL,language INTEGER NOT NULL,condition INTEGER,
 type_only INTEGER NOT NULL CHECK(type_only IN (0,1)),
 start_byte INTEGER NOT NULL,end_byte INTEGER NOT NULL CHECK(end_byte>=start_byte),
 line INTEGER NOT NULL CHECK(line>0),column_byte INTEGER NOT NULL CHECK(column_byte>0),
 end_line INTEGER NOT NULL CHECK(end_line>0),end_column_byte INTEGER NOT NULL CHECK(end_column_byte>0),
 FOREIGN KEY(file_id,scope_id) REFERENCES scopes(file_id,local_id)
);"#,
        atoms: &["expression", "relation", "language", "condition"],
        digests: &[],
        expressions: &[],
        text_expressions: &[],
        conflict: "",
    },
];

pub(crate) fn create(c: &Connection) -> Result<()> {
    for layout in LAYOUTS {
        c.execute_batch(layout.sql)?;
    }
    build_indexes(c)?;
    for layout in LAYOUTS {
        schema::create(c, layout)?;
        references::create(c, layout)?;
    }
    Ok(())
}

// Qualified names support overload numbering during extraction. All other
// secondary indexes below can wait until the parser has populated the tables.
const SECONDARY: &[(&str, &str)] = &[
    ("symbols_name", "symbols_rows(name_key,file_id,scope_id)"),
    ("symbols_owner", "symbols_rows(owner_id)"),
    ("symbols_identity", "symbols_rows(identity)"),
    (
        "bindings_lookup",
        "bindings_rows(file_id,scope_id,name_key,start_byte)",
    ),
    (
        "bindings_target",
        "bindings_rows(file_id,target_local,kind)",
    ),
    ("facts_source", "facts_rows(source_id,relation)"),
    ("facts_file", "facts_rows(file_id,relation)"),
];

pub(crate) fn build_indexes(c: &Connection) -> Result<()> {
    for (name, target) in SECONDARY {
        c.execute_batch(&format!("CREATE INDEX {name} ON {target}"))?;
    }
    Ok(())
}

pub(crate) fn begin_load(c: &Connection, cache: usize, deferred: bool) -> Result<()> {
    // Deferred indexes make the main load sequential. Do not retain random
    // access capacity through a second set of sort and publication buffers.
    let kib = if deferred {
        cache.min(3 << 20) / 1024
    } else {
        cache.min(8 << 20) * 7 / (4 * 1024)
    };
    c.pragma_update(Some("main"), "cache_size", -(kib as i64))?;
    if deferred {
        if c.is_autocommit() {
            return Err(rusqlite::Error::InvalidQuery);
        }
        for (name, target) in SECONDARY {
            let expected = format!("CREATE INDEX {name} ON {target}");
            let valid: bool = c.query_row(
                "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema
                 WHERE type='index' AND name=?1 AND sql=?2)",
                [*name, &expected],
                |row| row.get(0),
            )?;
            if !valid {
                return Err(rusqlite::Error::ModuleError(format!(
                    "unexpected index definition for {name}"
                )));
            }
            c.execute_batch(&format!("DROP INDEX main.{name}"))?;
        }
    }
    Ok(())
}

pub(crate) fn finish_load(c: &Connection, cache: usize) -> Result<()> {
    // The bulk insert cache is no longer needed. SQLite also uses the main
    // cache target to size each sorter for secondary indexes and publication.
    let kib = cache.min(2 << 20) / 1024;
    c.pragma_update(Some("main"), "cache_size", -(kib as i64))?;
    c.release_memory()
}
