// Purpose: 한 세대의 C/C++ 가시성 표 구조를 쓰기 연결과 읽기 작업자가 공유한다.
// Pattern: Transaction Staging.
// Usage: 주 연결에서만 원본을 해석하고 작업자는 확정된 행을 전송받는다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/mod.rs, crates/kodstar-core/src/application/analysis/resolve/facts/parallel.rs.

use super::Connection;
use crate::domain::diagnostics::Result;

pub(in crate::application::analysis::resolve) fn create(c: &Connection) -> Result<()> {
    c.execute_batch(r#"CREATE TEMP TABLE IF NOT EXISTS cxx_guards(file INTEGER PRIMARY KEY,type_name TEXT,guard_key INTEGER);
        CREATE TEMP VIEW IF NOT EXISTS cxx_conditions AS
        SELECT s.id,CASE WHEN s.condition=g.type_name THEN ''
          WHEN substr(s.condition,-length(g.type_name)-4)=' && '||g.type_name THEN substr(s.condition,1,length(s.condition)-length(g.type_name)-4)
          ELSE COALESCE(s.condition,'') END AS effective
        FROM symbols s LEFT JOIN cxx_guards g ON g.file=s.file_id
        WHERE s.language IN ('c','cpp');
        CREATE TEMP TABLE IF NOT EXISTS cxx_conflicts(id INTEGER PRIMARY KEY,component INTEGER);
        CREATE INDEX IF NOT EXISTS cxx_conflict_groups ON cxx_conflicts(component);
        CREATE TEMP TABLE IF NOT EXISTS cxx_visible(file INTEGER,stop INTEGER,uncertain INTEGER,PRIMARY KEY(file,stop,uncertain)) WITHOUT ROWID;
        CREATE TEMP TABLE IF NOT EXISTS cxx_includes(source INTEGER,target INTEGER,PRIMARY KEY(source,target));
        CREATE TEMP TABLE IF NOT EXISTS cxx_roots(file INTEGER PRIMARY KEY,root INTEGER NOT NULL);
        CREATE TEMP TABLE IF NOT EXISTS cxx_paths(source INTEGER,target INTEGER,PRIMARY KEY(source,target)) WITHOUT ROWID;
        CREATE TEMP VIEW IF NOT EXISTS cxx_reach AS SELECT r.file source,p.target
            FROM cxx_roots r JOIN cxx_paths p ON p.source=r.root;
        CREATE INDEX IF NOT EXISTS cxx_included_by ON cxx_includes(target,source);
        CREATE TEMP TABLE IF NOT EXISTS cxx_include_facts(file INTEGER,start INTEGER,conditional INTEGER,
            PRIMARY KEY(file,start,conditional)) WITHOUT ROWID;
        CREATE TEMP TABLE IF NOT EXISTS cxx_include_conditions(file INTEGER,scope INTEGER,module INTEGER,site INTEGER,conditional INTEGER,target INTEGER,inferred INTEGER,ordinal INTEGER,
            PRIMARY KEY(file,scope,module,site)) WITHOUT ROWID;
        CREATE INDEX IF NOT EXISTS cxx_consumers ON cxx_include_conditions(target,file);
        CREATE INDEX IF NOT EXISTS cxx_include_sites ON cxx_include_conditions(file,site);
        CREATE TEMP TABLE IF NOT EXISTS cxx_inline_owners(
            file INTEGER PRIMARY KEY,owner INTEGER,position INTEGER,uncertain INTEGER);
        CREATE TEMP TABLE IF NOT EXISTS cpp_namespace_spans(
            file INTEGER,first INTEGER,last INTEGER,digest TEXT,PRIMARY KEY(file,first,last,digest));
         CREATE INDEX IF NOT EXISTS cpp_namespace_hash ON cpp_namespace_spans(digest);
         CREATE TEMP TABLE IF NOT EXISTS cpp_namespace_tokens(
            digest TEXT PRIMARY KEY,key INTEGER) WITHOUT ROWID;
        CREATE TEMP TABLE IF NOT EXISTS macro_intervals(
            file INTEGER,first INTEGER,last INTEGER NOT NULL,PRIMARY KEY(file,first)) WITHOUT ROWID;
        CREATE TEMP TABLE IF NOT EXISTS macro_headers(binding INTEGER PRIMARY KEY,restricted INTEGER NOT NULL DEFAULT 0);
        CREATE TEMP TABLE IF NOT EXISTS macro_aliases(id INTEGER PRIMARY KEY,file INTEGER,guarded INTEGER,direct INTEGER,until_site INTEGER);
        CREATE TEMP TABLE IF NOT EXISTS macro_expansions(
            fact INTEGER,target INTEGER,conditional INTEGER NOT NULL,operand INTEGER NOT NULL,PRIMARY KEY(fact,target)) WITHOUT ROWID;
        CREATE TEMP TABLE IF NOT EXISTS macro_sites(
            file INTEGER, scope INTEGER, site INTEGER, last INTEGER, name INTEGER, arity INTEGER, external INTEGER NOT NULL,
            PRIMARY KEY(file,scope,site,last,name)) WITHOUT ROWID;
        CREATE TEMP TABLE IF NOT EXISTS macro_callees(hash TEXT PRIMARY KEY,name TEXT) WITHOUT ROWID;
"#)?;
    c.execute_batch(super::macros::directives::VIEW)?;
    Ok(())
}

pub(in crate::application::analysis::resolve) const SHARED: &[(&str, &str)] = &[
    ("cxx_guards", "file,type_name,guard_key"),
    ("cxx_conflicts", "id,component"),
    ("cxx_includes", "source,target"),
    ("cxx_roots", "file,root"),
    ("cxx_paths", "source,target"),
    ("cxx_inline_owners", "file,owner,position,uncertain"),
    (
        "cxx_include_conditions",
        "file,scope,module,site,conditional,target,inferred,ordinal",
    ),
    ("cpp_namespace_spans", "file,first,last,digest"),
    ("macro_intervals", "file,first,last"),
    ("macro_headers", "binding,restricted"),
    ("macro_aliases", "id,file,guarded,direct,until_site"),
    ("macro_expansions", "fact,target,conditional,operand"),
    ("macro_sites", "file,scope,site,last,name,arity,external"),
    ("macro_callees", "hash,name"),
];
