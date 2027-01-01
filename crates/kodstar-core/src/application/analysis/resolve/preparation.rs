// Purpose: 실제 정의와 hint에 필요한 전역 해석 준비만 선택.
// Pattern: Coordinator.
// Usage: resolver가 staging과 고정 statement를 준비한 후 호출.
// Related: crates/kodstar-core/src/application/analysis/resolve/mod.rs, crates/kodstar-core/src/application/analysis/resolve/identities.rs.

use super::{cxx, identities, owners, prepared::Prepared};
use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use crate::infrastructure::index::cached::Sql;

pub(super) fn run<'conn>(
    c: &Sql<'conn>,
    cancel: &Cancellation,
    prepared: &mut Prepared<'conn>,
    all: bool,
) -> Result<()> {
    if all {
        identities::run(c, cancel)?;
    }
    super::namespaces::prepare_paths(c)?;
    let cxx: bool = c.cached_row("SELECT EXISTS(SELECT 1 FROM symbols_rows WHERE language IN (SELECT id FROM atoms WHERE value IN ('c','cpp')))", [], |r| r.get(0))?;
    if cxx {
        cxx::reset(c, prepared, cancel)?;
        if !all {
            prepared.prepare_headers(c, cancel)?;
        }
    }
    if !all {
        let added: bool = c.cached_row("SELECT EXISTS(SELECT 1 FROM append_symbols)", [], |r| {
            r.get(0)
        })?;
        if added {
            identities::added::run(c, cancel)?;
            let owners: bool = c.cached_row("SELECT EXISTS(SELECT 1 FROM bindings b JOIN symbol_additions s ON s.file_id=b.file_id AND s.local_id=b.target_local WHERE b.kind='owner_hint')", [], |r| r.get(0))?;
            if owners {
                owners::reset(c, true)?;
                owners::run(c, cancel, prepared, true)?;
                identities::added::rebuild(c)?;
            }
        }
        return Ok(());
    }
    if cxx {
        cxx::types::run(c, cancel)?;
        identities::rebuild(c)?;
    }
    let owners: bool = c.cached_row("SELECT EXISTS(SELECT 1 FROM bindings_rows WHERE kind IN (SELECT id FROM atoms WHERE value='owner_hint'))", [], |r| r.get(0))?;
    if owners {
        owners::reset(c, false)?;
    }
    prepared.prepare_full(c, cancel)?;
    if owners {
        owners::run(c, cancel, prepared, false)?;
    }
    if cxx {
        cxx::declarations::run(c, cancel)?;
        cxx::functions::run(c, cancel)?;
        prepared.prepare_headers(c, cancel)?;
    }
    // An in-memory Rust owner update only changes owner_id. Identity is
    // derived from the syntax and resolved keys, neither of which changed.
    if cxx || (owners && prepared.index.is_none()) {
        identities::rebuild(c)?;
    }
    Ok(())
}

pub(super) const STAGING: &str = r#"CREATE TEMP TABLE IF NOT EXISTS resolution_candidates(id INTEGER PRIMARY KEY);
CREATE TEMP TABLE IF NOT EXISTS resolution_modules(depth INTEGER,id INTEGER,PRIMARY KEY(depth,id));
CREATE TEMP TABLE IF NOT EXISTS resolution_saved(lookup_scope INTEGER,id INTEGER,PRIMARY KEY(lookup_scope,id));
CREATE TEMP TABLE IF NOT EXISTS resolution_members(id INTEGER PRIMARY KEY);
CREATE TEMP TABLE IF NOT EXISTS resolution_externals(scope INTEGER,key TEXT,PRIMARY KEY(scope,key));
DELETE FROM resolution_externals;
CREATE TEMP TABLE IF NOT EXISTS resolution_module_owners(depth INTEGER,file_id INTEGER,owner_id INTEGER,PRIMARY KEY(depth,file_id,owner_id));
CREATE TEMP TABLE IF NOT EXISTS namespace_paths(language INTEGER,package INTEGER,name TEXT,file_id INTEGER,owner_id INTEGER,
    analyzed INTEGER NOT NULL,PRIMARY KEY(language,package,name,owner_id)) WITHOUT ROWID;
CREATE TEMP TABLE IF NOT EXISTS resolution_returns(
                depth INTEGER,id INTEGER,PRIMARY KEY(depth,id)
             );
             CREATE TEMP TABLE IF NOT EXISTS resolution_return_results(
                depth INTEGER,id INTEGER,PRIMARY KEY(depth,id)
             );
CREATE TEMP TABLE IF NOT EXISTS resolution_fields(depth INTEGER,id INTEGER,PRIMARY KEY(depth,id)); CREATE TEMP TABLE IF NOT EXISTS resolution_field_results(depth INTEGER,id INTEGER,PRIMARY KEY(depth,id));
CREATE TEMP TABLE IF NOT EXISTS resolution_canonical(id INTEGER PRIMARY KEY);

CREATE TEMP TABLE IF NOT EXISTS resolution_dependencies(
    fact_id INTEGER,kind TEXT,lookup_key TEXT,found INTEGER,
    PRIMARY KEY(fact_id,kind,lookup_key)
) WITHOUT ROWID;
CREATE TEMP TABLE IF NOT EXISTS resolution_relationships(
    id INTEGER PRIMARY KEY,fact_id INTEGER,source_id INTEGER,target_id INTEGER,
    external_key TEXT,resolution TEXT,rule TEXT,reason TEXT
);
DELETE FROM resolution_dependencies;
DELETE FROM resolution_relationships;"#;

pub(super) const PATH_CACHES: &str = r#"CREATE TEMP TABLE IF NOT EXISTS resolution_configuration_selection(file_id INTEGER PRIMARY KEY,configuration INTEGER);
CREATE TEMP TABLE IF NOT EXISTS resolution_configuration_seen(root INTEGER,id INTEGER,PRIMARY KEY(root,id));
CREATE TEMP TABLE IF NOT EXISTS resolution_path_patterns(root INTEGER,pattern TEXT,configuration INTEGER,PRIMARY KEY(root,pattern));
CREATE TEMP TABLE IF NOT EXISTS resolution_workspace_seen(root INTEGER PRIMARY KEY);
CREATE TEMP TABLE IF NOT EXISTS resolution_workspace_packages(root INTEGER,name TEXT,manifest INTEGER,PRIMARY KEY(root,manifest));
CREATE TEMP TABLE IF NOT EXISTS resolution_workspace_excluded(root INTEGER,manifest INTEGER,PRIMARY KEY(root,manifest));
CREATE TEMP TABLE IF NOT EXISTS resolution_package_candidates(depth INTEGER,manifest INTEGER,PRIMARY KEY(depth,manifest));
CREATE TEMP TABLE IF NOT EXISTS resolution_package_entries(depth INTEGER,priority TEXT,position INTEGER,target TEXT,native INTEGER);
CREATE TEMP TABLE IF NOT EXISTS go_workspace_selection(file INTEGER PRIMARY KEY,workspace INTEGER);
CREATE TEMP TABLE IF NOT EXISTS go_workspace_members(workspace INTEGER,manifest INTEGER,PRIMARY KEY(workspace,manifest));
CREATE TEMP TABLE IF NOT EXISTS go_workspace_ready(workspace INTEGER PRIMARY KEY);
DELETE FROM resolution_configuration_selection;
DELETE FROM resolution_configuration_seen;
DELETE FROM resolution_path_patterns;
DELETE FROM resolution_workspace_seen;
DELETE FROM resolution_workspace_packages;
DELETE FROM resolution_workspace_excluded;
DELETE FROM resolution_package_candidates;
DELETE FROM resolution_package_entries;
DELETE FROM go_workspace_selection;
DELETE FROM go_workspace_members;
DELETE FROM go_workspace_ready;"#;

pub(super) fn scratch(c: &Sql<'_>) -> Result<()> {
    c.execute_batch(STAGING)?;
    c.execute_batch("CREATE TEMP TABLE IF NOT EXISTS erl_links(fact INTEGER,target INTEGER,PRIMARY KEY(fact,target)) WITHOUT ROWID;
        DELETE FROM erl_links;")?;
    super::modules::scopes::reset(c)?;
    c.execute_batch(PATH_CACHES)?;
    super::python::mro::reset(c)?;
    super::javascript::reset(c)?;
    super::scala::prepare(c)?;
    super::php::members::reset(c)
}
