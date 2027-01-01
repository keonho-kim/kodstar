// Purpose: 분석 transaction과 정상 세대의 원자적 공개.
// Pattern: Coordinator.
// Usage: Engine init·자동 refresh에서 호출.
// Related: crates/kodstar-core/src/application/execution/context.rs, crates/kodstar-core/src/application/analysis/pipeline.rs.

//! Atomic publication of one analysis generation.
mod budget;
mod configurations;
mod demand;
mod discovery;
mod events;
mod extraction;
pub(in crate::application) mod graph;
mod incremental;
mod module_identity;
mod pipeline;
pub(super) mod resolve;
pub(in crate::application) mod resources;
mod routing;
mod workers;

use super::workspace::SelectedProject;
use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, Result};
use crate::domain::query::Refresh;
use crate::domain::results::{InitReport, Progress};
use crate::infrastructure::index;
use crate::infrastructure::{cache::now_seconds, project::storage::ProjectCache};
use std::time::Instant;

#[derive(Clone, Debug, Default)]
pub struct InitOptions {
    pub path: Option<std::path::PathBuf>,
    pub full: bool,
    pub verify: bool,
}

impl InitOptions {
    pub(super) fn refresh(&self) -> Refresh {
        if self.verify {
            Refresh::Verify
        } else {
            Refresh::Metadata
        }
    }
}

pub(crate) struct Session<'a> {
    pub(in crate::application) memo: &'a graph::rules::Memo,
    pub selected: &'a SelectedProject,
    pub database: &'a std::path::Path,
    pub cache: &'a ProjectCache,
    pub started: Instant,
}

pub(crate) struct Outcome {
    pub report: InitReport,
    pub moved_from: Option<Vec<u8>>,
}

pub(crate) fn run(
    session: Session<'_>,
    connection: &mut rusqlite::Connection,
    force_full: bool,
    cancel: &Cancellation,
    progress: &mut dyn FnMut(&Progress) -> Result<()>,
) -> Result<Outcome> {
    let _span = tracing::info_span!("analysis", full = force_full).entered();
    let Session {
        memo,
        database,
        selected,
        cache,
        started: start,
    } = session;
    let token = selected
        .snapshot
        .as_ref()
        .ok_or_else(|| Error::operation("missing input inventory"))?
        .token();
    let previous = index::metadata::previous(connection, token)?;
    let moved = previous.root != selected.root.as_os_str().as_encoded_bytes();
    let generation = previous.generation;
    let indexed_at = previous.indexed_at()?;
    let fingerprint = selected.settings.fingerprint()?;
    let full = force_full
        || moved
        || previous.root_identity.as_deref() != Some(&selected.identity)
        || previous.config != fingerprint
        || !previous.compatible()?;
    let next_generation = generation
        .checked_add(1)
        .ok_or_else(|| Error::operation("index generation overflow"))?;
    // Verification has already rehashed every file. Only a complete generation
    // bound to that inventory and the same analysis configuration can be reused.
    let reusable = !full && generation > 0 && previous.current;
    let mut workers = selected.settings.jobs;
    let (changed, parsed, reused, deleted, at) = if reusable {
        cancel.check()?;
        (false, 0, None, 0, indexed_at)
    } else {
        let _scope = index::runtime::BusyScope::enter(cancel);
        // A query may have checked the generation on a pooled reader. The
        // project writer lock spans both the check and this change of handle.
        if connection.is_readonly(rusqlite::MAIN_DB)? {
            *connection = index::open(
                database,
                &selected.root,
                true,
                selected.settings.db_cache_bytes,
            )?;
        }
        let transaction =
            connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let outcome: Result<(bool, u64, u64, u64, u64)> = (|| {
            index::runtime::limit_reads(&transaction, selected.settings.memory_budget)?;
            if moved {
                index::metadata::relocate(&transaction, &selected.root)?;
            }
            index::prepare_write(&transaction)?;
            index::links::begin(&transaction)?;
            incremental::capture_contracts(&transaction)?;
            transaction.execute_batch("CREATE TEMP TABLE IF NOT EXISTS seen_files(path BLOB PRIMARY KEY); CREATE TEMP TABLE IF NOT EXISTS changed_files(id INTEGER PRIMARY KEY);
                CREATE TEMP TABLE IF NOT EXISTS dependent_files(id INTEGER PRIMARY KEY);
                CREATE TEMP TABLE IF NOT EXISTS affected_facts(id INTEGER PRIMARY KEY);
                CREATE TEMP TABLE IF NOT EXISTS deleted_files(id INTEGER PRIMARY KEY);
                CREATE TEMP TABLE IF NOT EXISTS body_files(id INTEGER PRIMARY KEY,granular INTEGER NOT NULL DEFAULT 0);
                CREATE TEMP TABLE IF NOT EXISTS pending_lookup_keys(id INTEGER PRIMARY KEY);
                CREATE TEMP TABLE IF NOT EXISTS invalidated_lookup_keys(id INTEGER PRIMARY KEY);
                DELETE FROM seen_files; DELETE FROM changed_files; DELETE FROM dependent_files; DELETE FROM affected_facts; DELETE FROM deleted_files; DELETE FROM relation_prior;
                DELETE FROM pending_lookup_keys; DELETE FROM invalidated_lookup_keys; DELETE FROM body_files;")?;
            index::statistics::delta::reset(
                &transaction,
                !full && generation > 0,
                selected.settings.fact_batch_bytes / 64,
            )?;
            index::statistics::inputs::begin(&transaction, !full && generation > 0)?;
            index::append_reuse::begin(&transaction)?;
            let initial = generation == 0 && previous.source_token.is_none();
            let recount = full || initial;
            if initial {
                index::ranked_terms::begin_initial(&transaction)?;
            }
            if recount {
                index::atoms::batch::begin(&transaction, initial)?;
            }
            let pipeline::Output {
                mut changed,
                mut parsed,
                reused,
                mut resolution,
                jobs,
            } = pipeline::extract(
                pipeline::Input {
                    database,
                    selected,
                    full,
                    initial,
                },
                &transaction,
                cancel,
                progress,
            )?;
            workers = jobs;
            index::body_reuse::clear(&transaction)?;
            let deleted: u64 =
                transaction
                    .query_row("SELECT COUNT(*) FROM deleted_files", [], |row| row.get(0))?;
            let semantic_deletions =
                deleted > 0 && index::inert_inputs::semantic_deletions(&transaction)?;
            let scoped_deletions =
                semantic_deletions && !full && index::invalidation::capture_deleted(&transaction)?;
            if scoped_deletions {
                index::statistics::delta::remember_deleted(&transaction)?;
                resolution = resolution.max(incremental::Resolution::Selected);
            }
            if semantic_deletions && !scoped_deletions {
                resolution.reset_all(&transaction)?;
            }
            if deleted > 0 {
                changed = true;
                transaction.execute(
                    "DELETE FROM relation_blocks WHERE file_id IN (SELECT id FROM deleted_files)",
                    [],
                )?;
                index::relations::remove_targets(&transaction, None)?;
                transaction.execute(
                    "DELETE FROM files WHERE id IN (SELECT id FROM deleted_files)",
                    [],
                )?;
            }
            changed |= full || previous.source_token.as_deref() != Some(token);
            let (configuration_changed, configuration_parsed) =
                configurations::run(selected, &transaction, cancel, progress)?;
            changed |= configuration_changed;
            if full
                || (semantic_deletions && !scoped_deletions)
                || configuration_changed
                || incremental::contracts_changed(&transaction)?
            {
                resolution.reset_all(&transaction)?;
            }
            parsed += configuration_parsed;
            let at = if changed {
                if resolution == incremental::Resolution::All {
                    progress(&Progress::phase("project_links"))?;
                    configurations::dotnet::run(&transaction, &selected.root, cancel)?;
                }
                if resolution != incremental::Resolution::None {
                    let root = (resolution == incremental::Resolution::All)
                        .then_some(selected.root.as_path());
                    configurations::swift::run(&transaction, root, cancel)?;
                }
                let counts = if resolution == incremental::Resolution::None {
                    index::links::publish(&transaction, false, cancel)?
                } else {
                    resolve::run(
                        &transaction,
                        cancel,
                        resolution,
                        progress,
                        workers,
                        selected,
                    )?
                };
                index::routes::refresh(
                    &transaction,
                    resolution == incremental::Resolution::All,
                    selected.settings.memory_budget / 8,
                    cancel,
                )?;
                graph::refresh(
                    &transaction,
                    resolution == incremental::Resolution::All,
                    memo,
                    workers,
                    (selected.settings.memory_budget / 32).clamp(65536, 8 * 1024 * 1024),
                    cancel,
                )?;
                index::ranked_terms::refresh(&transaction, cancel, initial)?;
                let update = match (resolution, counts) {
                    (_, Some(totals)) => index::statistics::Update::Projected(totals),
                    (incremental::Resolution::None, _) => index::statistics::Update::Files,
                    (incremental::Resolution::Selected, _) => index::statistics::Update::Selected,
                    (incremental::Resolution::All, _) => index::statistics::Update::All,
                };
                if recount {
                    index::atoms::batch::finish(&transaction, cancel)?;
                }
                index::atoms::collect(&transaction)?;
                progress(&Progress::phase("publish"))?;
                index::statistics::refresh(&transaction, next_generation, update)?;
                let at = now_seconds()?;
                index::metadata::complete(
                    &transaction,
                    next_generation,
                    &fingerprint,
                    at,
                    token,
                    &selected.identity,
                )?;
                at
            } else {
                index::statistics::inputs::finish(&transaction)?;
                index::metadata::clear_error(&transaction)?;
                indexed_at
            };
            cancel.check()?;
            cache.verify()?;
            if crate::infrastructure::filesystem::project_identity(&selected.root)?
                != selected.identity
            {
                return Err(Error::operation(
                    "project directory changed before publication",
                ));
            }
            Ok((changed, parsed, reused, deleted, at))
        })();
        let outcome = match outcome {
            Ok(value) => value,
            Err(error) => {
                let _cleanup = index::runtime::BusyScope::cleanup();
                transaction.finish().map_err(|rollback| {
                    Error::caused_by(
                        format!("analysis failed ({error}); rollback failed"),
                        rollback,
                    )
                })?;
                index::metadata::failed(connection, &error)?;
                return Err(error);
            }
        };
        transaction.commit()?;
        let (changed, parsed, reused, deleted, at) = outcome;
        (changed, parsed, Some(reused), deleted, at)
    };
    let mut coverage = index::statistics::read(connection)?;
    coverage.reused_files = reused.unwrap_or(coverage.scanned_files);
    Ok(Outcome {
        moved_from: moved.then_some(previous.root),
        report: InitReport {
            maintenance: None,
            root: selected.root.to_string_lossy().into_owned(),
            root_encoding: crate::infrastructure::cache::paths::encoding(&selected.root),
            cache_encoding: crate::infrastructure::cache::paths::encoding(&cache.directory),
            cache: cache.directory.to_string_lossy().into_owned(),
            generation: if changed { next_generation } else { generation },
            indexed_at: at,
            changed,
            parsed_files: parsed,
            deleted_files: deleted,
            workers,
            duration_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
            coverage,
        },
    })
}
