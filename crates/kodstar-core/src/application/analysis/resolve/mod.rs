// Purpose: 저장된 fact 순회와 해석 결과·의존성 저장.
// Pattern: Coordinator.
// Usage: 세대 공개 전 analysis가 호출.
// Related: crates/kodstar-core/src/application/analysis/mod.rs, crates/kodstar-core/src/application/analysis/resolve/lexical.rs.

//! Resolve stored facts and publish their lookup dependencies in the same transaction.
mod atoms;
mod bindings;
mod budget;
mod builtins;
mod callable_values;
mod catalog;
mod cxx;
mod dispatch;
mod ejs;
mod erlang;
mod external_scopes;
mod facts;
mod field_types;
mod go;
mod http;
mod identities;
pub(in crate::application) mod indexed_paths;
mod injection;
mod inputs;
mod java;
mod javascript;
mod kotlin;
mod lexical;
mod lisp;
mod lookup_context;
mod members;
mod modules;
mod namespaces;
mod owners;
mod paths;
mod php;
mod preparation;
mod prepared;
mod publication;
mod python;
mod qualified;
mod razor;
mod returns;
mod reuse;
mod ruby;
mod rust;
mod scala;
mod scope_imports;
mod scopes;
mod semantic;
mod sets;
mod source_quality;
mod swift;

use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::Result;
use crate::domain::languages::Language;
use crate::infrastructure::cache::paths::path_from_bytes;
use crate::infrastructure::index::cached::Sql as Connection;
use std::path::PathBuf;

struct FileContext {
    id: i64,
    language: Language,
    input_format: Option<Language>,
    module: String,
    package: String,
    package_id: i64,
    path: PathBuf,
    declared_namespace: String,
}
#[derive(Clone)]
struct Binding {
    scope: u32,
    target: Option<u32>,
    module: Option<String>,
    imported: Option<String>,
    type_name: Option<String>,
    kind: String,
    position: usize,
}

pub(super) fn run(
    database: &rusqlite::Connection,
    cancel: &Cancellation,
    selection: super::incremental::Resolution,
    progress: &mut dyn FnMut(&crate::domain::results::Progress) -> Result<()>,
    jobs: usize,
    selected: &crate::application::workspace::SelectedProject,
) -> Result<Option<crate::infrastructure::index::links::Counts>> {
    let _span = tracing::info_span!("resolve").entered();
    progress(&crate::domain::results::Progress::phase("resolve_prepare"))?;
    let connection = &Connection::new(database)?;
    let all = selection == super::incremental::Resolution::All;
    if all {
        crate::infrastructure::index::relations::clear_all(connection)?;
        connection.cached_execute(
            "DELETE FROM facts_rows WHERE relation IN
             (SELECT id FROM atoms WHERE value IN ('overrides','dispatch_candidate'))
             OR (language=(SELECT id FROM atoms WHERE value='go')
                AND relation=(SELECT id FROM atoms WHERE value='implements')
                AND expression IN (SELECT id FROM atoms WHERE value LIKE '@go-interface:%'))",
            [],
        )?;
    } else {
        let _span = tracing::info_span!("select_affected").entered();
        crate::infrastructure::index::invalidation::prepare_partial(connection)?;
    }
    preparation::scratch(connection)?;
    ejs::diagnostics(connection)?;
    erlang::prepare(connection, cancel)?;
    let mut prepared = prepared::Prepared::new(database)?;
    {
        let _span = tracing::info_span!("prepare_lookup").entered();
        preparation::run(connection, cancel, &mut prepared, all)?;
    }
    cxx::macros::diagnostics(
        connection,
        prepared.native_macros,
        prepared.directives.as_deref(),
        selected,
        cancel,
    )?;
    prepared.prepare_quality(connection, cancel)?;
    let lisp: bool = connection.cached_row(
        "SELECT EXISTS(SELECT 1 FROM atoms WHERE value='commonlisp')",
        [],
        |r| r.get(0),
    )?;
    if lisp {
        connection.execute_batch(lisp::PACKAGES)?;
    }
    http::routes::prepare(connection, cancel, &prepared)?;
    let merged: bool =
        connection.cached_row("SELECT EXISTS(SELECT 1 FROM symbol_aliases)", [], |r| {
            r.get(0)
        })?;

    progress(&crate::domain::results::Progress::phase("resolve"))?;
    facts::run(
        connection,
        cancel,
        &mut prepared,
        merged,
        all,
        jobs,
        progress,
    )?;
    // Drop the scope graph and fixed statements before writing index pages.
    let edges = prepared.buffer.take().map(std::cell::RefCell::into_inner);
    let journal = prepared.finish(connection);
    if all && jobs > 1 && edges.is_some() {
        crate::infrastructure::memory::release_unused();
    }
    publication::flush(connection, all, journal, edges, jobs, cancel)?;

    // Dispatch and Go method-set inference only append candidates. They
    // preserve the IDs and coverage of all resolved and missing relations.
    let counts = if all {
        crate::infrastructure::index::links::publish(connection, true, cancel)?
    } else {
        None
    };
    progress(&crate::domain::results::Progress::phase("dispatch"))?;
    // Method sets can only start at a Go symbol, including embedded inputs.
    let go: bool = connection.cached_row(
        "SELECT EXISTS(SELECT 1 FROM atoms a CROSS JOIN symbols_rows s ON s.language=a.id
         WHERE a.value='go')",
        [],
        |r| r.get(0),
    )?;
    if go && all {
        go::interfaces::run(connection, cancel)?;
    }
    dispatch::run(connection, cancel, !all)?;
    if go {
        if all {
            go::interfaces::dispatch(connection, cancel, false)?;
        } else {
            go::interfaces::refresh_calls(connection, cancel)?;
        }
    }
    // A live route page is nonempty by schema and the routing writer's invariant.
    // Existence needs no decoding of all block IDs in that page.
    connection.execute_batch("DELETE FROM relation_texts WHERE NOT EXISTS(SELECT 1 FROM relation_route_pages r WHERE r.kind=6 AND r.entity=relation_texts.id);")?;

    if all {
        Ok(counts)
    } else {
        crate::infrastructure::index::links::publish(connection, false, cancel)
    }
}

fn context(
    connection: &Connection,
    file: i64,
    language: Option<Language>,
) -> Result<Option<FileContext>> {
    let record: (String, String, String, Vec<u8>, String, i64) = connection.cached_row(
        "SELECT language,module,package,path,declared_module,package_id FROM files WHERE id=?1",
        [file],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        },
    )?;
    let input_format = record.0.parse().ok();
    let Some(language) = language.or(input_format) else {
        return Ok(None);
    };
    Ok(Some(FileContext {
        id: file,
        language,
        input_format,
        module: record.1,
        package: record.2,
        package_id: record.5,
        path: path_from_bytes(&record.3)?,
        declared_namespace: record.4,
    }))
}

struct Lookup<'conn, 'operation> {
    connection: &'operation Connection<'conn>,
    // A lookup can visit other files. Evidence always belongs to its input file.
    ram: Option<rust::work::Work<'operation>>,
    origin_file: i64,
    fact: Option<i64>,
    source: Option<i64>,
    relation: &'operation str,
    external_scope_id: usize,
    scope_sequence: usize,
    external_present: bool,
    getattr_shadowed: bool,
    allocation: bool,
    pending_external: smallvec::SmallVec<[String; 2]>,
    reason: Option<&'static str>,
    rule: &'static str,
    source_override: Option<i64>,
    forwarded_from: Option<(i64, bool)>,
    jump: Option<paths::Jump>,
    position: Option<usize>,
    expression_atom: Option<i64>,
    member_depth: usize,
    candidate_only: bool,
    language: Language,
    namespace: crate::domain::resolve::namespaces::Namespace,
    receiver: bool,
    ruby_side_checked: bool,
    ruby_side: Option<ruby::side::Side>,
    prepared: &'operation prepared::Prepared<'conn>,
}

impl Lookup<'_, '_> {
    fn dependency(&self, kind: &str, key: &str, found: bool) -> Result<()> {
        let Some(fact) = self.fact else { return Ok(()) };
        if let Some(work) = &self.ram {
            return work.record(kind, key, found);
        }
        self.prepared
            .journal
            .borrow_mut()
            .record(self.origin_file, fact, kind, key, found)
    }
}

impl<'conn, 'operation> Lookup<'conn, 'operation> {
    fn new(
        connection: &'operation Connection<'conn>,
        prepared: &'operation prepared::Prepared<'conn>,
        context: &FileContext,
        source: Option<i64>,
        fact: Option<i64>,
        relation: &'operation str,
        expression: &str,
    ) -> Self {
        prepared.start_lookup();
        Self {
            connection,
            prepared,
            source,
            ram: None,
            origin_file: context.id,
            fact,
            relation,
            external_scope_id: 0,
            scope_sequence: 0,
            external_present: false,
            getattr_shadowed: false,
            allocation: false,
            pending_external: Default::default(),
            reason: None,
            rule: "lexical_binding",
            source_override: None,
            forwarded_from: None,
            jump: None,
            position: None,
            expression_atom: None,
            member_depth: 0,
            candidate_only: false,
            language: context.language,
            namespace: crate::domain::resolve::namespaces::Namespace::usage(
                context.language,
                relation,
                expression,
            ),
            receiver: false,
            ruby_side_checked: false,
            ruby_side: None,
        }
    }
}
