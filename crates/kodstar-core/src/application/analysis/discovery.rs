// Purpose: 파일 발견·변경 판정과 제한된 입력 전달.
// Pattern: Producer.
// Usage: pipeline이 단일 변경은 쓰기 연결에서, 병렬 탐색은 전용 reader에서 호출.
// Related: crates/kodstar-core/src/application/analysis/pipeline.rs, crates/kodstar-core/src/application/analysis/events.rs.

use super::budget::ByteBudget;
use super::events::{Event, Events, InputKind, Work};
use super::incremental::inputs::Selection;
use super::module_identity::{LastPackage, module_identity};
use crate::application::workspace::SelectedProject;
use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, Result};
use crate::domain::languages::Language;
use crate::infrastructure::index::{self, write::FileRecord};
use crate::infrastructure::{formats::auxiliary, inventory::inputs, languages};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

pub(super) struct Pipeline<'a> {
    pub(super) selected: &'a SelectedProject,
    pub(super) database: &'a Path,
    pub(super) full: bool,
    pub(super) inputs: Arc<ByteBudget>,
    pub(super) events: Events,
}

pub(super) struct Inventory {
    pub partial: bool,
    pub retained: u64,
}

impl Pipeline<'_> {
    pub(super) fn produce(
        &self,
        sender: super::routing::Router,
        mut selection: Selection,
    ) -> Result<Inventory> {
        let _scope = index::runtime::BusyScope::enter(&self.events.cancel);
        selection.connection.bind_scanner()?;
        let reader = index::open(
            self.database,
            &self.selected.root,
            false,
            self.selected.settings.db_cache_bytes,
        )?;
        index::runtime::limit_reads(&reader, self.selected.settings.memory_budget)?;

        self.scan(&reader, sender, selection, &self.events.cancel)
    }

    pub(super) fn scan(
        &self,
        reader: &rusqlite::Connection,
        sender: super::routing::Router,
        selection: Selection,
        cancel: &Cancellation,
    ) -> Result<Inventory> {
        let view = Rc::new(selection.connection);
        let overrides: Vec<_> = self
            .selected
            .settings
            .language_overrides
            .iter()
            .map(|(pattern, language)| {
                globset::Glob::new(pattern).map(|glob| (glob.compile_matcher(), *language))
            })
            .collect::<std::result::Result<_, _>>()
            .map_err(|error| Error::caused_by("compile language overrides", error))?;
        let mut previous_query = index::previous::PreviousFiles::new(reader)?;
        let mut touched = 0u64;
        let mut packages = LastPackage::default();
        let settings = &self.selected.settings;
        // Large parse trees can coexist with small files, but two such
        // trees must not be resident together. Keep the ordinary job count
        // and return the entire reservation when the worker drops its input.
        let majority = settings.input_pool()? / 2 + 1;
        let load = |entry: &mut inputs::Entry| -> Result<_> {
            let size = entry.size() as usize;
            let staging = settings.input_bytes(size)?;
            let charge = if size >= 256 * 1024 {
                staging.max(majority)
            } else {
                staging
            };
            let permit = self.inputs.reserve(charge, cancel)?;
            let source = entry.read(settings.max_file_bytes, cancel)?;
            Ok((permit, source))
        };
        let mut emit = |mut entry: inputs::Entry| {
            let previous = previous_query.get(&entry.relative)?;
            touched += u64::from(previous.is_some());
            let unchanged = !self.full
                && previous.as_ref().is_some_and(|old| {
                    old.hash == entry.content_hash() && old.size == entry.size()
                });
            let mut detected_input = None;
            if entry.detect_prefix {
                entry.language = if unchanged {
                    previous.as_ref().and_then(|old| old.language.parse().ok())
                } else if entry
                    .relative
                    .extension()
                    .is_some_and(|extension| extension == "h" || extension == "in")
                    && entry.size() <= self.selected.settings.max_file_bytes as u64
                {
                    let (input, source) = load(&mut entry)?;
                    let language = languages::detect(&entry.relative, &source);
                    detected_input = Some((input, source));
                    language
                } else {
                    entry.detect_from_prefix(cancel)?
                };
            }
            let kind = if let Some(language) = entry.language {
                Some(InputKind::Code(language))
            } else if auxiliary::configuration::recognized(&entry.relative)
                || previous.as_ref().is_some_and(|old| old.configuration)
            {
                Some(InputKind::Configuration)
            } else {
                auxiliary::language(&entry.relative).map(InputKind::Auxiliary)
            };
            let (identity_language, language, status) = match kind {
                Some(InputKind::Code(lang)) => (Some(lang), lang.as_str(), "analyzed"),
                Some(InputKind::Configuration) => {
                    (Some(Language::TypeScript), "auxiliary", "auxiliary")
                }
                Some(InputKind::Auxiliary(lang)) => (Some(lang), "auxiliary", "auxiliary"),
                None => (None, "unsupported", "unsupported"),
            };
            let package_path = packages.lookup(&entry, identity_language)?;
            let (package, module) = module_identity(
                &self.selected.root,
                &entry.relative,
                identity_language,
                &package_path,
            );
            let mut record = FileRecord {
                path: entry.relative.clone(),
                language: language.into(),
                module,
                package,
                content_hash: entry.content_hash(),
                size: entry.size(),
                status,
            };
            let oversized = entry.size() > self.selected.settings.max_file_bytes as u64;
            if kind.is_some() && oversized {
                record.status = "skipped";
            }
            let previous = previous.filter(|old| !self.full && old.same_context(&record));
            // Skipped inputs need no source read, even during verification.
            if unchanged && previous.is_some() {
                return self.events.send(Event::Reuse(entry.relative));
            }
            let Some(kind) = kind else {
                return self.events.send(Event::Skip {
                    record,
                    reason: "unsupported_input",
                });
            };
            if oversized {
                return self.events.send(Event::Skip {
                    record,
                    reason: "file_size_limit",
                });
            }
            let (input, source) = match detected_input {
                Some(input) => input,
                None => load(&mut entry)?,
            };
            let prefix = previous.as_ref().and_then(|old| {
                usize::try_from(old.size)
                    .ok()
                    .map(|bytes| crate::domain::facts::append::Prefix {
                        bytes,
                        hash: old.hash,
                    })
            });
            let previous = previous.and_then(|old| old.fingerprints);
            let work = Work {
                record,
                kind,
                source,
                previous,
                prefix,
                _input: input,
            };
            sender.send(work, cancel)
        };
        inputs::walk(
            Rc::clone(&view),
            selection.partial,
            &self.selected.settings.exclude,
            &overrides,
            cancel,
            &mut emit,
        )?;
        drop(emit);
        if selection.partial {
            let mut q = view.prepare(
                "SELECT path FROM snapshot_changes
                WHERE kind=-1",
            )?;
            let mut rows = q.query([])?;
            while let Some(row) = rows.next()? {
                cancel.check()?;
                let path = crate::infrastructure::cache::paths::path_from_bytes(
                    &row.get::<_, Vec<u8>>(0)?,
                )?;
                if previous_query.get(&path)?.is_some() {
                    touched += 1;
                    self.events.send(Event::Remove { path })?;
                }
            }
        }
        Ok(Inventory {
            partial: selection.partial,
            retained: if selection.partial {
                selection
                    .previous_files
                    .checked_sub(touched)
                    .ok_or_else(|| {
                        Error::operation("changed input count exceeds the prior analysis")
                    })?
            } else {
                0
            },
        })
    }
}
