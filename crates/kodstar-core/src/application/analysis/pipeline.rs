// Purpose: 분석 worker 실행·취소·join과 이벤트 저장.
// Pattern: Coordinator.
// Usage: 분석 transaction 소유자가 호출.
// Related: crates/kodstar-core/src/application/analysis/mod.rs, crates/kodstar-core/src/application/analysis/discovery.rs.

use super::budget::ByteBudget;
use super::discovery::Pipeline;
use super::events::{Events, Inbox, Work};
use super::incremental::Resolution;
use crate::application::workspace::SelectedProject;
use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, Result};
use crate::domain::results::Progress;
use crate::infrastructure::index;
use crossbeam_channel as channel;
use rusqlite::Connection;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

mod start;
mod writer;

pub(super) struct Input<'a> {
    pub(super) database: &'a Path,
    pub(super) selected: &'a SelectedProject,
    pub(super) full: bool,
    pub(super) initial: bool,
}

pub(super) struct Output {
    pub changed: bool,
    pub parsed: u64,
    pub reused: u64,
    pub resolution: Resolution,
    pub jobs: usize,
}

pub(super) fn extract(
    input: Input<'_>,
    connection: &Connection,
    cancel: &Cancellation,
    progress: &mut dyn FnMut(&Progress) -> Result<()>,
) -> Result<Output> {
    let mut output = run(Input { ..input }, connection, cancel, progress)?;
    super::demand::expand(&input, connection, cancel, progress, &mut output)?;
    Ok(output)
}

pub(super) fn run(
    input: Input<'_>,
    connection: &Connection,
    cancel: &Cancellation,
    progress: &mut dyn FnMut(&Progress) -> Result<()>,
) -> Result<Output> {
    let Input {
        database,
        selected,
        full,
        initial,
    } = input;
    progress(&Progress::phase("parse"))?;
    let selection = super::incremental::inputs::prepare(selected, connection, full, cancel)?;
    let large = initial
        && selection.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM snapshot_files LIMIT 1 OFFSET 127)",
            [],
            |row| row.get::<_, bool>(0),
        )?;
    let tuned;
    let selected = if large && selected.auto_jobs {
        tuned = super::resources::parallel(selected);
        &tuned
    } else {
        selected
    };
    let jobs = selected.settings.jobs;
    let deferred = large && jobs >= 4;
    if large {
        index::records::begin_load(connection, selected.settings.db_cache_bytes, deferred)?;
    }
    let span = tracing::info_span!("extract", jobs).entered();
    let connection = &index::cached::Sql::new(connection)?;
    let internal = Cancellation::default();
    let (events_tx, events_rx) = channel::bounded(selected.settings.jobs * 4);
    let (work_tx, work_rx) = channel::bounded::<Work>(selected.settings.jobs);
    let inputs = ByteBudget::new(selected.settings.input_pool()?)?;
    let worker_failure = Arc::new(Mutex::new(None));
    let events = Events {
        sender: events_tx,
        bytes: ByteBudget::new(selected.settings.queue_bytes)?,
        cancel: internal.clone(),
        failure: Arc::clone(&worker_failure),
    };
    let resources = super::resources::Resources::new(selected)?;
    let output = thread::scope(|scope| {
        let messages = Inbox {
            receiver: events_rx,
            cancel: internal.clone(),
        };
        let producer = Pipeline {
            selected,
            database,
            full,
            inputs,
            events: events.clone(),
        };
        let router = super::routing::Router { general: work_tx };
        // finish discovery before writing without a second SQLite connection.
        let mut inventory = None;
        let discovery = if selection.single {
            inventory = Some(producer.scan(connection, router, selection, cancel)?);
            drop(producer);
            None
        } else {
            Some(scope.spawn(move || {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    producer.produce(router, selection)
                })) {
                    Ok(Ok(inventory)) => Some(inventory),
                    Ok(Err(error)) => {
                        producer.events.fail(error);
                        None
                    }
                    Err(_) => {
                        producer
                            .events
                            .fail(Error::operation("analysis scanner panicked"));
                        None
                    }
                }
            }))
        };
        let workers = if discovery.is_some() {
            selected.settings.jobs
        } else {
            1
        };
        for worker in 0..workers {
            let receiver = work_rx.clone();
            let events = events.clone();
            let fact_limit = selected.settings.fact_batch_bytes;
            let resources = resources.clone();
            thread::Builder::new()
                .name("kodstar-analysis".into())
                .stack_size(super::resources::GENERAL_STACK_BYTES)
                .spawn_scoped(scope, move || {
                    super::workers::run(worker, receiver, events, fact_limit, resources);
                })
                .map_err(|error| Error::caused_by("start analysis worker", error))?;
        }
        drop(work_rx);
        drop(events);
        let mut writer = writer::Writer::new(connection, full, selected.settings.fact_batch_bytes);
        let mut failure = None;
        loop {
            if cancel.is_cancelled() && failure.is_none() {
                internal.cancel();
                failure = Some(Error::new(
                    crate::domain::diagnostics::ErrorKind::Cancelled,
                    "operation cancelled",
                ));
            }
            let message = match messages.receiver.recv_timeout(Duration::from_millis(25)) {
                Ok(message) => message,
                Err(channel::RecvTimeoutError::Timeout) => continue,
                Err(channel::RecvTimeoutError::Disconnected) => break,
            };
            let result: Result<()> = (|| {
                if failure.is_some() {
                    return Ok(());
                }
                writer.accept(message.event, cancel, progress)?;
                Ok(())
            })();
            if let Err(error) = result {
                if failure.is_none() {
                    failure = Some(error);
                }
                internal.cancel();
            }
        }
        if let Some(discovery) = discovery {
            inventory = discovery
                .join()
                .map_err(|_| Error::operation("analysis scanner panicked"))?;
        }
        let worker_error = worker_failure
            .lock()
            .map_err(|_| Error::operation("analysis failure state lock poisoned"))?
            .take();
        if let Some(error) = failure.or(worker_error) {
            Err(error)
        } else {
            writer.finish(inventory, jobs)
        }
    })?;
    drop(span);
    if large {
        index::records::finish_load(connection, selected.settings.db_cache_bytes)?;
        // All parser arenas have been dropped before the sort and graph pass.
        crate::infrastructure::memory::release_unused();
    }
    if deferred {
        let _span = tracing::info_span!("build_indexes").entered();
        index::records::build_indexes(connection)?;
    }
    Ok(output)
}
