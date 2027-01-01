// Purpose: 파일 이벤트 저장·본문 재사용과 분석 진행의 단일 writer 상태 소유.
// Pattern: Single Writer.
// Usage: pipeline 조정자가 channel 이벤트를 순서대로 전달.
// Related: crates/kodstar-core/src/application/analysis/pipeline.rs, crates/kodstar-core/src/application/analysis/pipeline/start.rs.

use super::super::{
    discovery::Inventory,
    events::Event,
    incremental::{Resolution, ReusePolicy},
};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result, SourceNote},
    facts::Fingerprints,
    results::Progress,
    source::SourceSpan,
};
use crate::infrastructure::{
    cache::paths::path_bytes,
    index::{self, cached::Sql},
};
use rusqlite::params;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

pub(super) struct Writer<'conn, 'operation> {
    connection: &'operation Sql<'conn>,
    full: bool,
    fact_budget: usize,
    reuse: ReusePolicy,
    files: HashMap<PathBuf, index::facts::FileFacts>,
    writer: Option<index::facts::FactWriter<'operation>>,
    changed: bool,
    resolution: Resolution,
    parsed: u64,
    reused: u64,
}
impl<'conn, 'operation> Writer<'conn, 'operation> {
    pub(super) fn new(connection: &'operation Sql<'conn>, full: bool, fact_budget: usize) -> Self {
        Self {
            connection,
            full,
            fact_budget,
            reuse: ReusePolicy::default(),
            files: HashMap::new(),
            writer: None,
            changed: false,
            resolution: Resolution::None,
            parsed: 0,
            reused: 0,
        }
    }

    pub(super) fn finish(self, inventory: Option<Inventory>, jobs: usize) -> Result<super::Output> {
        if !self.files.is_empty() {
            return Err(Error::operation("analysis ended with unfinished files"));
        }
        let inventory =
            inventory.ok_or_else(|| Error::operation("analysis inventory did not complete"))?;
        if !inventory.partial {
            self.connection.execute_batch(
                "INSERT OR IGNORE INTO deleted_files
                    SELECT id FROM files WHERE path NOT IN (SELECT path FROM seen_files);",
            )?;
        }
        Ok(super::Output {
            changed: self.changed,
            parsed: self.parsed,
            reused: self.reused + inventory.retained,
            resolution: self.resolution,
            jobs,
        })
    }

    pub(super) fn accept(
        &mut self,
        event: Event,
        cancel: &Cancellation,
        progress: &mut dyn FnMut(&Progress) -> Result<()>,
    ) -> Result<()> {
        match event {
            Event::Failed {
                record,
                issue,
                message,
            } => {
                // A syntax error may arrive after an earlier batch from the
                // same new file. replace clears the persisted prefix as well.
                self.files.remove(&record.path);
                self.resolution.reset_all(self.connection)?;
                progress(&Progress::task(
                    "input_failed",
                    record.path.to_string_lossy().into_owned(),
                    Some(message.clone()),
                ))?;
                index::failures::replace(self.connection, record, issue, &message)?;
                self.changed = true;
                self.parsed += 1;
            }
            Event::Remove { path } => {
                self.connection.execute(
                    "INSERT OR IGNORE INTO deleted_files SELECT id FROM files WHERE path=?1",
                    [path_bytes(&path)],
                )?;
            }
            Event::Begin {
                record,
                mut change,
                partial,
            } => {
                if partial.is_some() || index::failures::was_partial(self.connection, &record.path)?
                {
                    self.resolution.reset_all(self.connection)?;
                    change = super::super::events::FileChange::Replace;
                }
                let context = super::start::file(
                    self.connection,
                    &record,
                    &change,
                    self.full,
                    &mut self.reuse,
                    &mut self.resolution,
                    self.fact_budget,
                )?;
                self.files.insert(record.path, context);
                self.changed = true;
            }
            Event::Facts { path, facts } => {
                let context = self
                    .files
                    .get_mut(path.as_ref())
                    .ok_or_else(|| Error::operation("fact arrived outside its file transaction"))?;
                let sink = match &mut self.writer {
                    Some(writer) => writer,
                    slot @ None => slot.insert(index::facts::FactWriter::new(self.connection)?),
                };
                sink.persist_group(context, facts, cancel)?;
            }
            Event::End {
                path,
                fingerprints,
                notes,
                partial,
            } => {
                self.end_extraction(&path, fingerprints, &notes, partial, progress)?;
                return self.parsed(progress);
            }
            Event::UnchangedFacts {
                record,
                span,
                scope_ends,
                notes,
                partial,
            } => {
                self.refresh_unchanged(&record, span, &scope_ends, &notes, partial, progress)?;
                return self.parsed(progress);
            }
            Event::Reuse(path) => {
                self.connection.cached_execute(
                    "INSERT OR IGNORE INTO seen_files VALUES(?1)",
                    [path_bytes(&path)],
                )?;
                self.reused += 1;
            }
            Event::Skip { record, reason } => {
                self.connection.cached_execute(
                    "INSERT OR IGNORE INTO seen_files VALUES(?1)",
                    [path_bytes(&record.path)],
                )?;
                if index::inert_inputs::unchanged_kind(self.connection, &record)? {
                    record.refresh_metadata(self.connection)?;
                    self.changed = true;
                    return Ok(());
                }
                self.resolution.reset_all(self.connection)?;
                let id = record.persist(self.connection)?;
                index::write::clear_file(self.connection, id)?;
                index::failures::report(self.connection, id, reason, reason, None)?;
                self.changed = true;
            }
        }
        Ok(())
    }
}

impl Writer<'_, '_> {
    fn parsed(&mut self, progress: &mut dyn FnMut(&Progress) -> Result<()>) -> Result<()> {
        self.parsed += 1;
        progress(&Progress {
            completed_files: self.parsed + self.reused,
            source_bytes: 0,
            ..Progress::phase("parse")
        })
    }

    fn end_extraction(
        &mut self,
        path: &Path,
        fingerprints: Fingerprints,
        notes: &[SourceNote],
        partial: Option<SourceSpan>,
        progress: &mut dyn FnMut(&Progress) -> Result<()>,
    ) -> Result<()> {
        let context = self
            .files
            .remove(path)
            .ok_or_else(|| Error::operation("file completion has no matching extraction"))?;
        // A new file may have streamed earlier batches before recovery
        // classified it as partial. Invalidate misses in other files too.
        if partial.is_some() && self.resolution != Resolution::All {
            self.resolution.reset_all(self.connection)?;
        }
        if context.call_reuse {
            index::body_reuse::finish(self.connection, context.id)?;
        }
        // Replacements start with a clean record. Only retained definitions
        // can still carry diagnostics to clear.
        let retained = context.preserves_definitions() || context.addition.is_some();
        if retained || !notes.is_empty() {
            index::failures::notes(self.connection, context.id, notes)?;
        }
        if retained || partial.is_some() {
            self.partial(context.id, partial, notes, path, progress)?;
        }
        if self.resolution == Resolution::Selected
            && !retained
            && !self.reuse.completed_file(self.connection, context.id)?
        {
            self.resolution.reset_all(self.connection)?;
        }
        // Both fingerprints are already canonical 32-byte values. Updating
        // the text view would re-encode every other column of the file.
        self.connection.cached_execute(
            "UPDATE files_rows SET facts_hash=?1,environment_hash=?2 WHERE id=?3",
            params![fingerprints.all, fingerprints.environment, context.id],
        )?;
        Ok(())
    }

    fn refresh_unchanged(
        &mut self,
        record: &index::write::FileRecord,
        span: SourceSpan,
        scope_ends: &[(u32, usize)],
        notes: &[SourceNote],
        partial: Option<SourceSpan>,
        progress: &mut dyn FnMut(&Progress) -> Result<()>,
    ) -> Result<()> {
        self.connection.cached_execute(
            "INSERT OR IGNORE INTO seen_files VALUES(?1)",
            [path_bytes(&record.path)],
        )?;
        record.refresh_unchanged(self.connection, span, scope_ends)?;
        let id: i64 = self.connection.query_row(
            "SELECT id FROM files WHERE path=?1",
            [path_bytes(&record.path)],
            |r| r.get(0),
        )?;
        if index::failures::was_partial(self.connection, &record.path)? != partial.is_some() {
            self.resolution.reset_all(self.connection)?;
        }
        index::failures::notes(self.connection, id, notes)?;
        self.partial(id, partial, notes, &record.path, progress)?;
        self.changed = true;
        Ok(())
    }

    fn partial(
        &self,
        file: i64,
        span: Option<SourceSpan>,
        notes: &[SourceNote],
        path: &Path,
        progress: &mut dyn FnMut(&Progress) -> Result<()>,
    ) -> Result<()> {
        index::failures::partial(self.connection, file, span, notes)?;
        if let Some(span) = span {
            progress(&Progress::task(
                "syntax_partial",
                path.to_string_lossy().into_owned(),
                Some(format!(
                    "recovered syntax at {}:{}; uncertain relationships remain candidates",
                    span.line, span.column
                )),
            ))?;
        }
        Ok(())
    }
}
