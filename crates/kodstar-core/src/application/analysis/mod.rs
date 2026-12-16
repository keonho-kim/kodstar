// Purpose: 분석 transaction과 정상 세대의 원자적 공개.
// Pattern: Coordinator.
// Usage: Engine init·자동 refresh에서 호출.
// Related: crates/kodstar-core/src/application/execution/context.rs, crates/kodstar-core/src/application/analysis/pipeline.rs.

//! Atomic publication of one analysis generation.
mod batches;
mod budget;
mod configuration_input;
mod configurations;
mod discovery;
mod dotnet_patterns;
mod dotnet_projects;
mod events;
mod extraction;
mod incremental;
mod module_identity;
mod native_inputs;
mod pipeline;
mod positions;
mod progress;
mod replay;
mod resolve;
pub(in crate::application) mod resources;
mod routing;
mod swift_projects;
mod workers;

use super::workspace::SelectedProject;
use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, Result};
use crate::domain::query::Refresh;
use crate::domain::results::{InitReport, MaintenanceReport, Progress};
use crate::infrastructure::cache::{ProjectCache, now_seconds};
use crate::infrastructure::index;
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
    pub selected: &'a SelectedProject,
    pub cache: &'a ProjectCache,
    pub database: &'a std::path::Path,
    pub started: Instant,
    pub maintenance: Option<MaintenanceReport>,
}

pub(crate) fn fingerprint(
    settings: &crate::application::workspace::settings::Settings,
) -> Result<String> {
    Ok(crate::infrastructure::clang::fingerprint(
        &settings.fingerprint()?,
        settings.native_phase_bytes()?,
    ))
}

pub(crate) fn run(
    session: Session<'_>,
    connection: &mut rusqlite::Connection,
    options: InitOptions,
    cancel: &Cancellation,
    progress: &mut dyn FnMut(&Progress) -> Result<()>,
) -> Result<InitReport> {
    let _span =
        tracing::info_span!("analysis", full = options.full, verify = options.verify).entered();
    let Session {
        selected,
        cache,
        database,
        started: start,
        maintenance,
    } = session;
    let checkpoint = selected
        .history
        .as_ref()
        .map(|state| state.checkpoint.as_str());
    let previous = index::metadata::previous(connection, checkpoint)?;
    let generation = previous.generation;
    let indexed_at = previous.indexed_at()?;
    let fingerprint = fingerprint(&selected.settings)?;
    let full = options.full
        || previous.repository.as_deref()
            != selected.history.as_ref().map(|s| s.repository.as_str())
        || previous.config != fingerprint
        || !previous.compatible()?;
    let next_generation = generation
        .checked_add(1)
        .ok_or_else(|| Error::operation("index generation overflow"))?;
    let reusable =
        !full && !options.verify && generation > 0 && checkpoint.is_some() && previous.current;
    let (changed, parsed, reused, deleted, at) = if reusable {
        cancel.check()?;
        (false, 0, None, 0, indexed_at)
    } else {
        let _scope = index::BusyScope::enter(cancel);
        let transaction =
            connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let outcome: Result<(bool, u64, u64, u64, u64)> = (|| {
            index::prepare_write(&transaction)?;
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
            let (mut changed, mut parsed, reused, mut resolution) = pipeline::run(
                pipeline::Input {
                    database,
                    selected,
                    full,
                    verify: options.verify,
                },
                &transaction,
                cancel,
                progress,
            )?;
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
            let checkpoint = selected
                .history
                .as_ref()
                .map(|state| state.checkpoint.as_str());
            let previous_checkpoint = index::metadata::checkpoint(&transaction)?;
            changed |= full || previous_checkpoint.as_deref() != checkpoint;
            index::limit_reads(&transaction, selected.settings.memory_budget)?;
            let (configuration_changed, configuration_parsed) =
                configurations::run(selected, &transaction, cancel, progress)?;
            changed |= configuration_changed;
            if full || (semantic_deletions && !scoped_deletions) || configuration_changed {
                resolution.reset_all(&transaction)?;
            }
            parsed += configuration_parsed;
            let at = if changed {
                index::limit_reads(&transaction, selected.settings.memory_budget)?;
                if resolution == incremental::Resolution::All {
                    progress(&Progress::phase("project_links"))?;
                    dotnet_projects::run(&transaction, &selected.root, cancel)?;
                    swift_projects::run(&transaction, &selected.root, cancel)?;
                }
                if resolution != incremental::Resolution::None {
                    resolve::run(&transaction, cancel, resolution, progress)?;
                }
                index::ranked_terms::refresh(&transaction, cancel)?;
                let update = match resolution {
                    incremental::Resolution::None => index::statistics::Update::Files,
                    incremental::Resolution::Selected => index::statistics::Update::Selected,
                    incremental::Resolution::All => index::statistics::Update::All,
                };
                index::atoms::collect(&transaction)?;
                progress(&Progress::phase("publish"))?;
                index::statistics::refresh(&transaction, next_generation, update)?;
                let at = now_seconds()?;
                index::metadata::complete(&transaction, next_generation, &fingerprint, at)?;
                at
            } else {
                index::statistics::inputs::finish(&transaction)?;
                index::metadata::clear_error(&transaction)?;
                indexed_at
            };
            cancel.check()?;
            index::metadata::bind_source(
                &transaction,
                checkpoint,
                selected.history.as_ref().map(|s| s.repository.as_str()),
            )?;
            Ok((changed, parsed, reused, deleted, at))
        })();
        let outcome = match outcome {
            Ok(value) => value,
            Err(error) => {
                let _cleanup = index::BusyScope::cleanup();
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
    Ok(InitReport {
        history: selected.history.clone(),
        maintenance,
        root: selected.root.to_string_lossy().into_owned(),
        root_encoding: crate::infrastructure::cache::paths::encoding(&selected.root),
        cache_encoding: crate::infrastructure::cache::paths::encoding(&cache.directory),
        cache: cache.directory.to_string_lossy().into_owned(),
        generation: if changed { next_generation } else { generation },
        indexed_at: at,
        changed,
        parsed_files: parsed,
        deleted_files: deleted,
        workers: selected.settings.jobs,
        duration_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        coverage,
    })
}
