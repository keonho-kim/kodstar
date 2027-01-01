// Purpose: 파일 사실의 부수 효과 없는 사전 추출과 검증된 결과 재생.
// Pattern: Functional Core / Imperative Shell.
// Usage: workers가 파일별 실패를 처리하기 전에 호출.
// Related: crates/kodstar-core/src/application/analysis/workers.rs, crates/kodstar-core/src/application/analysis/workers/extraction/replay.rs.

use crate::application::analysis::events::{Event, Events, FileChange, InputKind, Work};
use crate::domain::languages::Language;
use crate::domain::{
    diagnostics::{Error, ErrorKind, Result},
    facts::{Fact, Fingerprinter},
    source::SourceSpan,
};
use crate::infrastructure::parse::ParseSession;
use std::sync::Arc;

mod append;
mod batches;
mod positions;
mod replay;

pub(super) fn run(
    parser: &mut ParseSession,
    work: &Work,
    events: &Events,
    fact_limit: usize,
) -> Result<()> {
    let path = Arc::new(work.record.path.clone());
    // Without a prior fingerprint every language has the same decision:
    // replace the file and stream each fact once. The writer rolls back a
    // failed prefix and handles late partial diagnostics on End.
    let Some(previous) = work.previous.as_ref() else {
        events.send(Event::Begin {
            record: work.record.clone(),
            change: FileChange::Replace,
            partial: None,
        })?;
        return stream(parser, work, events, fact_limit, path).map_err(|e| input_error(work, e));
    };
    let prefix = work
        .prefix
        .as_ref()
        .filter(|_| !matches!(work.kind, InputKind::Code(Language::C | Language::Cpp)));
    let mut append = prefix.and_then(|prefix| {
        crate::domain::facts::append::Insertion::prefix(&work.source, prefix, fact_limit).map(
            |source| {
                crate::domain::facts::append::Tracker::new(
                    source,
                    previous.all,
                    fact_limit.min(65536),
                )
            },
        )
    });
    let mut probe = prefix.map(crate::domain::facts::append::Probe::new);
    let (fingerprints, mut facts, positions) = {
        let mut fingerprint = Fingerprinter::default();
        let window = fact_limit.min(65536);
        let positions_budget = window / 4;
        let window = window - positions_budget;
        let mut positions = positions::ScopeEnds::new(positions_budget);
        let mut replay = replay::Replay::new(
            window.min(fact_limit.saturating_sub(size_of::<super::super::events::Message>())),
        );
        super::super::extraction::run(
            parser,
            &path,
            &work.source,
            work.kind,
            &events.cancel,
            &mut |language, mut fact: Fact| {
                if let Some(probe) = &mut probe {
                    probe.push(&fact);
                }
                if let Some(append) = &mut append {
                    append.push(language, &mut fact);
                }
                fingerprint.push(language, &mut fact, &work.source);
                positions.push(&fact);
                replay.push(language, fact);
                Ok(())
            },
        )
        .map_err(|error| input_error(work, error))?;
        (fingerprint.finish(), replay.finish(), positions.finish())
    };
    if fingerprints.all == previous.all
        && let Some(scope_ends) = positions
    {
        return events.send(Event::UnchangedFacts {
            partial: parser.partial,
            notes: parser.notes.clone(),
            record: work.record.clone(),
            span: SourceSpan::at(&work.source, 0, work.source.len()),
            scope_ends,
        });
    }
    let preserve = fingerprints.environment == previous.environment;
    let candidate = if parser.partial.is_none() {
        append::candidate(parser, work, events, fact_limit, append, probe, &mut facts)?
    } else {
        None
    };
    if facts.is_none() {
        parser.replay();
    }
    events.send(Event::Begin {
        record: work.record.clone(),
        partial: parser.partial,
        change: candidate.map(FileChange::Append).unwrap_or(if preserve {
            FileChange::Body
        } else {
            FileChange::Replace
        }),
    })?;
    if let Some(facts) = facts {
        if !facts.is_empty() {
            events.send(Event::Facts {
                path: Arc::clone(&path),
                facts,
            })?;
        }
        return events.send(Event::End {
            partial: parser.partial,
            path,
            fingerprints,
            notes: parser.notes.clone(),
        });
    }
    stream(parser, work, events, fact_limit, path)
}

fn input_error(work: &Work, error: Error) -> Error {
    if error.kind != ErrorKind::Limit {
        return error;
    }
    let code = if matches!(work.kind, InputKind::Configuration) {
        "configuration_invalid"
    } else {
        "source_analysis_limit"
    };
    Error::input(code, error.to_string(), None)
}

fn stream(
    parser: &mut ParseSession,
    work: &Work,
    events: &Events,
    fact_limit: usize,
    path: Arc<std::path::PathBuf>,
) -> Result<()> {
    let mut fingerprint = Fingerprinter::default();
    let mut batch = batches::BatchSender::new(events, Arc::clone(&path), fact_limit);
    super::super::extraction::run(
        parser,
        &path,
        &work.source,
        work.kind,
        &events.cancel,
        &mut |language, mut fact| {
            fingerprint.push(language, &mut fact, &work.source);
            batch.push(language, fact)
        },
    )?;
    batch.flush()?;
    events.send(Event::End {
        partial: parser.partial,
        notes: parser.notes.clone(),
        path,
        fingerprints: fingerprint.finish(),
    })
}
