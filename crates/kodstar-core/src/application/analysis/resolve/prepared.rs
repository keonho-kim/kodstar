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
use crate::infrastructure::index::relations::bulk::Buffer;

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
    pub(super) index: Option<super::rust::index::Index>,
    pub(super) buffer: Option<RefCell<Buffer>>,
    pub(super) native_macros: bool,
    pub(super) native_calls: bool,
    pub(super) partial_sources: Cell<bool>,
    pub(super) module_exports: bool,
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
    counts: Plan<'conn>,
    staged: Publications<'conn>,
    immediate: Publications<'conn>,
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
        let counts = budget.prepare(
            "SELECT (SELECT COUNT(*) FROM (SELECT 1 FROM resolution_candidates LIMIT 2)),
           (SELECT COUNT(*) FROM (SELECT 1 FROM resolution_externals WHERE scope=0 LIMIT 2))",
        )?;
        let staged = Publications::new(&budget, "resolution_relationships")?;
        let immediate = Publications::new(&budget, "relationships")?;
        let cache_limit = (budget.limit / 64).min(65536);
        let reuse_limit = cache_limit.min(budget.remaining() / 4);
        budget.reserve(reuse_limit)?;
        let journal = Journal::new(c, budget.limit);
        budget.reserve(journal.limit)?;
        let lexical_limit = (budget.limit / 64)
            .min(512 * 1024)
            .min(budget.remaining() / 4);
        budget.reserve(lexical_limit)?;
        Ok(Self {
            index: None,
            buffer: None,
            lexical: RefCell::default(),
            lexical_limit,
            partial_sources: Cell::new(false),
            native_calls: c.query_row(
                "SELECT EXISTS(SELECT 1 FROM atoms WHERE value='clang_call')",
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

    pub(super) fn prepare_full(
        &mut self,
        c: &Connection,
        cancel: &crate::domain::cancellation::Cancellation,
    ) -> Result<()> {
        self.journal
            .get_mut()
            .buffer_initial(&self.budget, cancel)?;
        if self.budget.remaining() < 2 * super::rust::work::SCRATCH {
            return Ok(());
        }
        let limit = (self.budget.remaining() / 2).min(32 << 20);
        if let Some(index) = super::rust::index::Index::load(c, cancel, limit)? {
            tracing::info!(
                candidate_bytes = index.bytes,
                atom_bytes = index.atoms.as_ref().map_or(0, |table| table.bytes()),
                "Rust lookup snapshot"
            );
            self.budget.reserve(index.bytes)?;
            self.budget.reserve(super::rust::work::SCRATCH)?;
            let output = (self.budget.remaining() * 3 / 4).min(16 << 20);
            self.budget.reserve(output)?;
            self.buffer = Some(RefCell::new(Buffer::new(output, cancel)));
            self.index = Some(index);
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

    pub(super) fn counts(&self) -> Result<(i64, i64)> {
        let counts: (i64, i64) = self
            .counts
            .run(|statement| statement.query_row([], |r| Ok((r.get(0)?, r.get(1)?))))?;
        self.candidates_empty.set(counts.0 == 0);
        Ok(counts)
    }

    pub(super) fn rust(&self, params: impl Params) -> Result<()> {
        self.start_lookup();
        self.rust.execute(params)
    }

    pub(super) fn publications(&self, base: bool) -> &Publications<'conn> {
        if base { &self.immediate } else { &self.staged }
    }
}

const BINDINGS: &str = r#"SELECT scope_id,target_local,module_name,imported_name,type_name,kind,start_byte
FROM bindings
WHERE file_id=?1
  AND scope_id=?2
  /* exact binding guard */
  AND (name_key_id=(SELECT id FROM atoms WHERE value=?3) OR (?5='php' AND ?6 IN ('type','function') AND name_key=?3 COLLATE NOCASE) OR (?6='macro'
  AND name_key_id=(SELECT id FROM atoms WHERE value=?7)
  AND kind_id IN (SELECT id FROM atoms WHERE value IN ('import','export'))))
  AND (?6='any' OR namespace_id IN (SELECT id FROM atoms WHERE value IN ('any',?6)))
  AND kind_id NOT IN (SELECT id FROM atoms WHERE value='owner_hint')
  AND (?5<>'elixir' OR kind_id NOT IN (SELECT id FROM atoms WHERE value='elixir_import_exclusion'))
  AND (?5<>'php' OR (kind_id NOT IN (SELECT id FROM atoms WHERE value='php_method') AND kind_id NOT IN (SELECT id FROM atoms WHERE value='php_trait_alias') AND kind_id NOT IN (SELECT id FROM atoms WHERE value='php_trait_exclusion')))
  AND (?5<>'commonlisp' OR kind_id IN (SELECT id FROM atoms WHERE value IN ('lisp_local_function','local','parameter','parameter_default','alias')))
  AND (?5<>'go' OR kind_id NOT IN (SELECT id FROM atoms WHERE value='field'))
  AND (?8=0 OR kind_id NOT IN (SELECT id FROM atoms WHERE value IN ('local','parameter','parameter_default','call_result','alias')) OR NOT EXISTS(SELECT 1 FROM symbols s WHERE s.file_id=?1 AND s.local_id=?2 AND s.kind_id IN (SELECT id FROM atoms WHERE value IN ('class','module','file'))))
  AND (?5 NOT IN ('javascript','typescript') OR kind_id NOT IN (SELECT id FROM atoms WHERE value IN ('export','export_type','commonjs_export_module','commonjs_export_exports')))
ORDER BY CASE WHEN start_byte<=?4 OR kind_id IN (SELECT id FROM atoms WHERE value IN ('function','lisp_local_function','type','import','export','rust_constructor','value_constructor','value','razor_injection')) THEN 0 ELSE 1 END,CASE WHEN name_key_id=(SELECT id FROM atoms WHERE value=?3) THEN 0 ELSE 1 END,start_byte DESC,id DESC LIMIT 1"#;

const CANDIDATES: &str = r#"INSERT OR IGNORE INTO resolution_candidates SELECT s.id
FROM bindings b JOIN symbols s ON s.file_id=b.file_id
  AND s.local_id=b.target_local
WHERE b.file_id=?1
  AND b.scope_id=?2
  AND (b.name_key_id=(SELECT id FROM atoms WHERE value=?3) OR (?4='macro'
  AND b.name_key_id=(SELECT id FROM atoms WHERE value=?5)
  AND b.kind_id IN (SELECT id FROM atoms WHERE value IN ('import','export'))))
  AND (?4='any' OR b.namespace_id IN (SELECT id FROM atoms WHERE value IN ('any',?4)))
  AND b.target_local IS NOT NULL"#;

// Compare the single candidate's kind directly. Building sets of atom IDs for
// each individual lookup costs more than fetching the symbol's interned kind.
const RUST: &str = r#"DELETE FROM resolution_candidates WHERE NOT EXISTS (
    SELECT 1 FROM symbols_rows s JOIN atoms k ON k.id=s.kind_value
    WHERE s.id=resolution_candidates.id AND CASE ?1
        WHEN 'macro' THEN k.value='macro'
        WHEN 'type' THEN k.value IN ('module','struct','enum','trait','type','class','interface')
            OR EXISTS (SELECT 1 FROM bindings_rows b
                WHERE b.file_id=s.file_id AND b.target_local=s.local_id
                  AND b.kind=(SELECT id FROM atoms WHERE value='enum_case'))
        WHEN 'value' THEN k.value IN ('function','method','constructor')
            OR (k.value IN ('struct','field') AND (
                EXISTS (SELECT 1 FROM bindings_rows b
                    WHERE b.file_id=s.file_id AND b.target_local=s.local_id
                      AND b.kind=(SELECT id FROM atoms WHERE value='rust_constructor'))
                OR (?2<>'calls' AND (k.value='field' OR EXISTS (
                    SELECT 1 FROM bindings_rows b
                    WHERE b.file_id=s.file_id AND b.target_local=s.local_id
                      AND b.kind=(SELECT id FROM atoms WHERE value='value_constructor'))))
            ))
        ELSE 1 END
)"#;
