// Purpose: 해석 작업의 고정 SQL과 불변 표식 판정의 수명·메모리 관리.
// Pattern: Simple Module.
// Usage: resolve가 생성하고 binding·후보·증거·관계 저장이 빌림.
// Related: crates/kodstar-core/src/application/analysis/resolve/mod.rs, crates/kodstar-core/src/application/analysis/resolve/publication.rs, crates/kodstar-core/src/infrastructure/index/dependencies/journal.rs.

use crate::application::analysis::resolve::Binding;
use crate::domain::diagnostics::Result;
use crate::infrastructure::index::dependencies::journal::Journal;
use crate::infrastructure::index::fixed::{Budget, Plan};
use rusqlite::{Connection, OptionalExtension, Params};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

mod metrics;
mod shared;
mod statements;
use crate::infrastructure::index::relations::bulk::Buffer;
use statements::{BINDINGS, CANDIDATES, RUST};

pub(super) struct Publications<'conn> {
    pub(super) internal: Plan<'conn>,
    pub(super) external: Plan<'conn>,
    pub(super) unresolved: Plan<'conn>,
}

impl<'conn> Publications<'conn> {
    fn new(budget: &Rc<Budget<'conn>>, table: &str) -> Result<Self> {
        let insert = |body: &str| budget.prepare(&format!("INSERT INTO {table}{body}"));
        Ok(Self {
            internal: insert(
                "(fact_id,source_id,target_id,resolution,rule,reason) SELECT ?1,?2,id,?3,?4,?5 FROM resolution_candidates",
            )?,
            external: insert(
                "(fact_id,source_id,external_key,resolution,rule,reason) SELECT ?1,?2,key,?3,?4,?5 FROM resolution_externals WHERE scope=0",
            )?,
            unresolved: insert(
                "(fact_id,source_id,resolution,rule,reason) VALUES(?1,?2,'unresolved',?3,?4)",
            )?,
        })
    }
}

pub(super) struct Prepared<'conn> {
    pub(super) csharp: Option<std::sync::Arc<super::namespaces::csharp::Index>>,
    pub(super) catalog: Option<std::sync::Arc<super::catalog::Catalog>>,
    pub(super) index: Option<super::rust::index::Index>,
    pub(super) buffer: Option<RefCell<Buffer>>,
    pub(super) native_macros: bool,
    pub(super) headers: Option<std::sync::Arc<super::cxx::providers::Index>>,
    pub(super) macro_memo: RefCell<super::cxx::macros::memo::Memo>,
    pub(super) directives: Option<std::sync::Arc<super::cxx::macros::directives::Index>>,
    pub(super) cpp_literals: bool,
    pub(super) visibility: Cell<Option<(i64, usize, usize)>>,
    pub(super) quality: super::source_quality::Quality,
    pub(super) member_bases: bool,
    pub(super) module_exports: bool,
    pub(super) script_modules: RefCell<super::javascript::exports::Index>,
    pub(super) ruby_barriers: Cell<Option<super::ruby::barriers::Barriers>>,
    pub(super) lexical: RefCell<super::scopes::Lexical>,
    pub(super) lexical_limit: usize,
    pub(super) reuse: RefCell<super::reuse::Cache>,
    binding: Plan<'conn>,
    binding_exact: Plan<'conn>,
    candidates: Plan<'conn>,
    rust: Plan<'conn>,
    pub(super) journal: RefCell<Journal<'conn>>,
    candidates_empty: Cell<bool>,
    pub(super) externals_dirty: Cell<bool>,
    clear_candidates: Plan<'conn>,
    clear_externals: Plan<'conn>,
    internal_ids: Plan<'conn>,
    counts: Plan<'conn>,
    pub(super) staged: Publications<'conn>,
    pub(super) immediate: Publications<'conn>,
    budget: Rc<Budget<'conn>>,
}

impl<'conn> Prepared<'conn> {
    pub(super) fn new(c: &'conn Connection) -> Result<Self> {
        let budget = Budget::new(
            c,
            "prepared lookup statements exceed the working-memory read budget",
        )?;
        let binding = budget.prepare(BINDINGS)?;
        let binding_exact = budget.prepare(&BINDINGS.replace(
            "/* exact binding guard */",
            "AND name_key_id=(SELECT id FROM atoms WHERE value=?3)",
        ))?;
        let candidates = budget.prepare(CANDIDATES)?;
        let rust = budget.prepare(RUST)?;
        let clear_candidates = budget.prepare("DELETE FROM resolution_candidates")?;
        let clear_externals = budget.prepare("DELETE FROM resolution_externals")?;
        let internal_ids =
            budget.prepare("SELECT id FROM resolution_candidates ORDER BY id LIMIT 2")?;
        let counts = budget.prepare(
            "SELECT count(*), (SELECT count(*) FROM
               (SELECT 1 FROM resolution_externals WHERE scope=0 LIMIT 2)),min(id)
             FROM (SELECT id FROM resolution_candidates LIMIT 2)",
        )?;
        let staged = Publications::new(&budget, "resolution_relationships")?;
        let immediate = Publications::new(&budget, "relationships")?;
        let cache_limit = (budget.limit / 64).min(65536);
        let reuse_limit = cache_limit.min(budget.remaining() / 4);
        budget.reserve(reuse_limit)?;
        let journal = Journal::new(c, budget.limit);
        budget.reserve(journal.limit)?;
        // Large Python modules and amalgamated C++ headers can contain tens of thousands of
        // bindings. The active snapshot and any interleaved files
        // share one reservation for the lifetime of a single scan.
        let (cpp, native, python): (bool, bool, bool) = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM files_rows WHERE language=(SELECT id FROM atoms WHERE value='cpp')),
                    EXISTS(SELECT 1 FROM files_rows WHERE language=(SELECT id FROM atoms WHERE value='c')),
                    EXISTS(SELECT 1 FROM files_rows WHERE language=(SELECT id FROM atoms WHERE value='python'))",
            [],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
        )?;
        let lexical_limit = if cpp || native || python {
            (budget.limit / 12).min(3 << 20)
        } else {
            (budget.limit / 64).min(512 << 10)
        }
        .min(budget.remaining() / 4);
        budget.reserve(lexical_limit)?;
        if cpp || native {
            budget.reserve(super::cxx::macros::memo::Memo::BYTES)?;
        }
        let mut script_modules = super::javascript::exports::Index::default();
        if c.query_row("SELECT EXISTS(SELECT 1 FROM bindings_rows b WHERE b.kind IN (SELECT id FROM atoms WHERE value IN ('export','export_type')) AND b.module_name IS NOT NULL)",[],|r|r.get::<_,bool>(0))?{
            script_modules.remaining=(budget.remaining()/8).min(1<<20);
            budget.reserve(script_modules.remaining)?;
        }
        Ok(Self {
            script_modules: RefCell::new(script_modules),
            csharp: None,
            catalog: None,
            directives: None,
            macro_memo: RefCell::default(),
            headers: None,
            index: None,
            buffer: None,
            lexical: RefCell::default(),
            lexical_limit,
            visibility: Cell::new(None),
            quality: Default::default(),
            member_bases: false,
            cpp_literals: c.query_row(
                "SELECT EXISTS(SELECT 1 FROM atoms WHERE value='cpp_literal_arguments')",
                [],
                |r| r.get(0),
            )?,
            native_macros: c.query_row(
                "SELECT EXISTS(SELECT 1 FROM atoms a CROSS JOIN bindings_rows b ON b.kind=a.id
                 WHERE a.value='native_macro_context')",
                [],
                |row| row.get(0),
            )?,
            module_exports: super::modules::export_records::prepare_exports(c)?,
            ruby_barriers: Cell::new(None),
            reuse: RefCell::new(super::reuse::Cache::new(reuse_limit)),
            binding,
            binding_exact,
            candidates,
            rust,
            journal: RefCell::new(journal),
            candidates_empty: Cell::new(false),
            externals_dirty: Cell::new(false),
            clear_candidates,
            clear_externals,
            counts,
            internal_ids,
            staged,
            immediate,
            budget,
        })
    }

    pub(super) fn finish(
        self,
        pool: &crate::infrastructure::index::cached::Sql<'_>,
    ) -> Journal<'conn> {
        self.report(pool);
        self.journal.into_inner()
    }

    pub(super) fn buffer_results(
        &mut self,
        cancel: &crate::Cancellation,
        limit: usize,
    ) -> Result<()> {
        let capacity = (self.budget.remaining() * 3 / 4).min(limit);
        self.budget.reserve(capacity)?;
        self.buffer = Some(RefCell::new(Buffer::new(capacity, cancel)));
        Ok(())
    }

    pub(super) fn prepare_full(
        &mut self,
        c: &Connection,
        cancel: &crate::domain::cancellation::Cancellation,
    ) -> Result<()> {
        // Journal and relationship buffers can spill. The lookup snapshot
        // is all-or-nothing, so size it before reserving spillable buffers.
        // Leave at least half of the available bytes for publication.
        let snapshot_budget = (self.budget.remaining() / 2)
            .saturating_sub(super::rust::work::SCRATCH)
            .min(32 << 20);
        if snapshot_budget > 0
            && let Some(index) = super::rust::index::Index::load(c, cancel, snapshot_budget)?
        {
            tracing::info!(
                candidate_bytes = index.bytes,
                atom_bytes = index.atoms.as_ref().map_or(0, |table| table.bytes()),
                "Rust lookup snapshot"
            );
            self.budget.reserve(index.bytes)?;
            self.budget.reserve(super::rust::work::SCRATCH)?;
            self.index = Some(index);
        }
        self.journal
            .get_mut()
            .buffer_initial(&self.budget, cancel)?;
        if self.index.is_some() {
            self.buffer_results(cancel, 16 << 20)?;
        }
        Ok(())
    }

    pub(super) fn binding<P: Params>(&self, params: P, exact: bool) -> Result<Option<Binding>> {
        let query = if exact {
            &self.binding_exact
        } else {
            &self.binding
        };
        query.run(|statement| {
            statement
                .query_row(params, |r| {
                    Ok(Binding {
                        scope: r.get(0)?,
                        target: r.get(1)?,
                        module: r.get(2)?,
                        imported: r.get(3)?,
                        type_name: r.get(4)?,
                        kind: r.get(5)?,
                        position: r.get(6)?,
                    })
                })
                .optional()
        })
    }

    pub(super) fn candidates(&self, params: impl Params) -> Result<()> {
        self.start_lookup();
        self.candidates.execute(params)
    }

    pub(super) fn start_lookup(&self) {
        self.candidates_empty.set(false);
    }

    pub(super) fn clear(&self) -> Result<()> {
        if !self.candidates_empty.replace(false) {
            self.clear_candidates.execute([])?;
        }
        // counts only samples external scope zero. Clear nested scopes too.
        if self.externals_dirty.replace(false) {
            self.clear_externals.execute([])?;
        }
        Ok(())
    }

    pub(super) fn single_candidate(&self) -> Result<Option<i64>> {
        self.internal_ids.run(|q| {
            let mut rows = q.query([])?;
            let Some(first) = rows.next()? else {
                return Ok(None);
            };
            let id = first.get(0)?;
            Ok(rows.next()?.is_none().then_some(id))
        })
    }

    pub(super) fn counts(&self) -> Result<(i64, i64, Option<i64>)> {
        if !self.externals_dirty.get() {
            let (n, id) = self.internal_ids.run(|q| {
                let mut rows = q.query([])?;
                let Some(row) = rows.next()? else {
                    return Ok((0, None));
                };
                let first = row.get(0)?;
                Ok((if rows.next()?.is_some() { 2 } else { 1 }, Some(first)))
            })?;
            self.candidates_empty.set(n == 0);
            return Ok((n, 0, id));
        }
        let counts: (i64, i64, Option<i64>) = self
            .counts
            .run(|statement| statement.query_row([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?;
        self.candidates_empty.set(counts.0 == 0);
        Ok(counts)
    }

    pub(super) fn rust(&self, params: impl Params) -> Result<()> {
        self.start_lookup();
        self.rust.execute(params)
    }
}
