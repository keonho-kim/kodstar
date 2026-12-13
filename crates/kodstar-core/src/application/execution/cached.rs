// Purpose: 저장된 이력과 분석 세대를 서로 대조하고 조회 전에 읽기 시점을 고정한다.
// Pattern: Optimistic Read.
// Usage: Context 준비에서 일반 조회·고정 조회·저장 상태 보고의 배타 잠금을 생략한다.
// Related: crates/kodstar-core/src/application/execution/context.rs, crates/kodstar-core/src/infrastructure/history/reader.rs.

use super::{
    context::{Context, Plan, ProjectContext},
    refresh::{Published, Role},
    state::InputState,
};
use crate::application::{analysis, maintenance, query, workspace::SelectedProject};
use crate::infrastructure::{
    cache::{CacheStore, now_seconds},
    history::{Repository, checkpoints},
    index, installation,
};
use crate::{Cancellation, Error, Query, Refresh, Result};

pub(super) fn prepare(
    context: &mut Context<'_>,
    selected: &SelectedProject,
    plan: Plan<'_>,
    cancel: &Cancellation,
) -> Result<Option<ProjectContext>> {
    let mut published = None;
    let (query, revision, refresh) = match plan {
        Plan::StoredStatus => (None, None, Refresh::None),
        Plan::StoredRevision(rev, query) => (Some(query), Some(rev), Refresh::None),
        Plan::Read(refresh, query, refreshes) => {
            if refresh != Refresh::None {
                match refreshes.join(selected, refresh, cancel)? {
                    Role::Lead(leader) => {
                        context.leader = Some(leader);
                        return Ok(None);
                    }
                    Role::Follow(result) => published = Some(result),
                }
            }
            (Some(query), None, refresh)
        }
        _ => return Ok(None),
    };
    if !Repository::exists(&selected.root) {
        return Ok(None);
    }
    for _ in 0..2 {
        cancel.check()?;
        let Some(mut project) = pin(
            context.store,
            selected.clone(),
            query,
            revision,
            published.as_deref(),
            cancel,
        )?
        else {
            continue;
        };
        project.refresh = refresh;
        project.cache.touch()?;
        project.maintenance =
            maintenance::run(context.store, &project.selected, now_seconds()?, cancel)?;
        return Ok(Some(project));
    }
    Ok(None)
}

fn pin(
    store: &CacheStore,
    mut selected: SelectedProject,
    query: Option<&Query>,
    revision: Option<&str>,
    expected: Option<&Published>,
    cancel: &Cancellation,
) -> Result<Option<ProjectContext>> {
    let repository = match Repository::reader(&selected.root, cancel) {
        Ok(r) => r,
        // The initial schema transaction may still be in progress. Recheck under the lock.
        Err(e) if e.kind == crate::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let before = repository.read_stamp()?;
    repository.connection.execute_batch("BEGIN")?;
    if repository.has_checkout()? {
        return Ok(None);
    }
    let mut state = repository.state()?;
    if let Some(bound) = cancel.expected_repository() {
        repository.check_binding(bound)?;
    }
    if !installation::registered(store, &selected.root, &state.repository)? {
        return Ok(None);
    }
    let cache = match store.acquire(&selected.root, false, cancel) {
        Ok(cache) => cache,
        Err(e) if e.kind == crate::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let database = cache.directory.join(if revision.is_some() {
        "past.sqlite"
    } else {
        "index.sqlite"
    });
    if !database.is_file() {
        return Ok(None);
    }
    let connection = index::open(
        &database,
        &selected.root,
        false,
        selected.settings.db_cache_bytes,
    )?;
    // The connection belongs to this request. Dropping it rolls back every rejected attempt.
    connection.execute_batch("BEGIN")?;
    let (generation, checkpoint, error, config): (i64, Option<String>, Option<String>, String) =
        connection.query_row(
            "SELECT generation,checkpoint,last_error,config_hash FROM metadata WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
    if generation == 0 && query.is_some() {
        return Ok(None);
    }
    if generation > 0 {
        index::require_history(&connection, &state.repository, None)?;
    }
    let target = checkpoint
        .as_deref()
        .map(|id| checkpoints::resolve(&repository.connection, id))
        .transpose();
    if let Some(rev) = revision {
        let id = checkpoints::resolve(&repository.connection, rev)?;
        state.checkpoint = checkpoints::display(id);
        if checkpoint.as_ref() != Some(&state.checkpoint) {
            return Ok(None);
        }
        state.tracked_files = repository.connection.query_row(
            "SELECT tracked_files FROM checkpoints WHERE id=?1",
            [id],
            |row| row.get(0),
        )?;
        selected.historical = true;
    }
    if let Some(expected) = expected {
        if expected.generation != generation
            || expected.history.repository != state.repository
            || expected.history.branch != state.branch
            || expected.history.checkpoint != state.checkpoint
            || checkpoint.as_ref() != Some(&state.checkpoint)
            || error.is_some()
            || config != analysis::fingerprint(&selected.settings)?
        {
            return Ok(None);
        }
        state = expected.history.clone();
    }
    let files = query.map(|q| query::requested_files(&connection, &selected, q));
    repository.connection.execute_batch("ROLLBACK")?;
    if matches!(query, Some(Query::Changes { .. })) {
        // Keep the validated history snapshot through alias resolution and change folding.
        repository.connection.execute_batch("BEGIN")?;
        if repository.has_checkout()? {
            return Ok(None);
        }
    }
    if before != repository.read_stamp()? {
        return Ok(None);
    }
    if let Some(id) = target? {
        selected.snapshot = Some(repository.snapshot(id));
    } else if generation > 0 {
        return Err(Error::operation("published index has no source checkpoint"));
    }
    state.analysis_checkpoint = checkpoint;
    state.analysis_error = error;
    selected.history = Some(state);
    Ok(Some(ProjectContext {
        connection,
        database,
        files,
        repository,
        cache,
        selected,
        input: if revision.is_some() {
            InputState::Revision
        } else {
            InputState::Current
        },
        report: None,
        maintenance: None,
        refresh: Refresh::None,
    }))
}
