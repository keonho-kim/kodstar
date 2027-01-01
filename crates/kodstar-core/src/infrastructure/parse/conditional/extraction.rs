// Purpose: 정상 투영을 먼저 추출하고 누락된 구간에만 오류 복구 결과를 보충한다.
// Pattern: Bounded Selection and Replay.
// Usage: ParseSession이 최초 추출과 지문 확인 후 재생할 때 같은 분기 증거를 사용한다.
// Related: crates/kodstar-core/src/infrastructure/parse/conditional/projection.rs, crates/kodstar-core/src/infrastructure/parse/conditional/coverage.rs.

use super::{
    Plan,
    facts::Merger,
    projection::{Buffer, Witness},
};
use crate::{
    domain::{cancellation::Cancellation, diagnostics::Result, facts::Fact, languages::Language},
    infrastructure::parse::{ParseSession, file_root, walk},
};
use tree_sitter::{Language as Grammar, Tree};

// Selection lives only until replay or end_file. A different spelling or
// grammar starts from a fresh parse, even when every byte offset matches.
pub(in crate::infrastructure::parse) struct Selection {
    digest: blake3::Hash,
    language: Language,
    views: Vec<Witness>,
    original: bool,
}

impl Selection {
    pub(in crate::infrastructure::parse) fn matches_original(
        &self,
        language: Language,
        source: &[u8],
    ) -> bool {
        self.original && self.language == language && self.digest == blake3::hash(source)
    }
}

impl ParseSession {
    pub(in crate::infrastructure::parse) fn extract_conditional(
        &mut self,
        input: walk::Input<'_>,
        grammar: &Grammar,
        plan: &Plan,
        cancel: &Cancellation,
        emit: &mut dyn FnMut(Fact) -> Result<()>,
    ) -> Result<()> {
        self.reset_syntax();
        let language = input.syntax.language;
        let digest = blake3::hash(input.source);
        let cached = self
            .selection
            .take()
            .filter(|s| s.digest == digest && s.language == language);
        file_root(input.path, input.source, emit)?;
        let mut reducer = Merger::new(
            self.fact_limit.saturating_mul(4),
            input.source.len(),
            cancel,
            emit,
        );
        let mut buffer = Buffer::new(plan, input.source);
        let mut extract = |session: &mut Self, buffer: &Buffer<'_>, tree: Tree| -> Result<()> {
            session.record_partial(&tree);
            reducer.begin()?;
            let projection = buffer.view();
            walk::Input {
                syntax: input.syntax,
                expansion: input.expansion,
                path: input.path,
                origin: input.origin,
                source: projection.source,
                projection: Some(&projection),
            }
            .extract(&tree, session.fact_limit, cancel, &mut |fact| {
                reducer.push(fact)
            })
        };
        let parse = |session: &mut Self, source: &[u8]| {
            session.parse_candidate(grammar, input.path, source, cancel)
        };
        let replay = |session: &mut Self, buffer: &mut Buffer<'_>, w: &Witness| -> Result<Tree> {
            buffer.select(&w.active, cancel)?;
            if let Some(edits) = &w.edits {
                return buffer.patched(edits, |source| parse(session, source));
            }
            let bytes = buffer.view().source;
            let tree = parse(session, bytes)?;
            Ok(session
                .repair_tree(language, grammar, input.path, bytes, tree, cancel)?
                .0)
        };
        if let Some(previous) = cached {
            for witness in previous.views {
                let tree = replay(self, &mut buffer, &witness)?;
                extract(self, &buffer, tree)?;
            }
            return reducer.finish();
        }
        let mut coverage = plan.coverage(cancel)?;
        let native = matches!(language, crate::Language::C | crate::Language::Cpp);
        let mut views = Vec::new();
        let mut failures = Vec::<Witness>::new();
        let mut repair_bytes = self.fact_limit / 4;
        let mut choices = plan.projections(cancel);
        let mut next = choices.next_active(&coverage, false)?;
        while let Some(active) = next {
            buffer.select(&active, cancel)?;
            let bytes = buffer.view().source;
            let tree = parse(self, bytes)?;
            let (tree, patched) =
                self.repair_tree(language, grammar, input.path, bytes, tree, cancel)?;
            if !tree.root_node().has_error() {
                coverage.record(&active);
                views.push(Witness::capture(
                    active,
                    bytes,
                    &patched,
                    &mut repair_bytes,
                    cancel,
                )?);
                extract(self, &buffer, tree)?;
                next = choices.next_active(&coverage, true)?;
                continue;
            }
            next = choices.next_active(&coverage, !views.is_empty())?;
            if !coverage.needs(&active) {
                continue;
            }
            let witness = Witness::capture(active, bytes, &patched, &mut repair_bytes, cancel)?;
            // A failed view normally has to wait for all clean alternatives.
            // If it is the last one and none before it can contribute, use
            // the tree still in hand. Never retain two projection trees.
            if !native && next.is_none() && !failures.iter().any(|f| coverage.needs(&f.active)) {
                coverage.record(&witness.active);
                views.push(witness);
                extract(self, &buffer, tree)?;
            } else {
                failures.push(witness);
            }
        }
        drop(choices);
        let mut damaged = Vec::new();
        for failed in failures {
            if coverage.complete() {
                break;
            }
            if coverage.needs(&failed.active) {
                if native
                    && let Some((directives, body)) =
                        plan.isolate_definitions(input.source, &failed.active)
                {
                    // A definition inside an expression is valid preprocessing
                    // input, not an operand. Both views must parse independently
                    // before either can replace a damaged tree.
                    buffer.select(&directives, cancel)?;
                    let macros = parse(self, buffer.view().source)?;
                    let root = macros.root_node();
                    let clean = !root.has_error()
                        && root.named_children(&mut root.walk()).all(|n| {
                            matches!(n.kind(), "preproc_def" | "preproc_function_def" | "comment")
                        });
                    drop(macros);
                    if clean {
                        buffer.select(&body, cancel)?;
                        let bytes = buffer.view().source;
                        let raw = parse(self, bytes)?;
                        let (tree, patched) =
                            self.repair_tree(language, grammar, input.path, bytes, raw, cancel)?;
                        if !tree.root_node().has_error() {
                            views.push(Witness::capture(
                                body,
                                bytes,
                                &patched,
                                &mut repair_bytes,
                                cancel,
                            )?);
                            extract(self, &buffer, tree)?;
                            buffer.select(&directives, cancel)?;
                            let raw = buffer.view().source;
                            views.push(Witness::capture(
                                directives,
                                raw,
                                raw,
                                &mut repair_bytes,
                                cancel,
                            )?);
                            let defs = parse(self, raw)?;
                            extract(self, &buffer, defs)?;
                            coverage.record(&failed.active);
                            continue;
                        }
                    }
                }
                coverage.record(&failed.active);
                damaged.push(failed);
            }
        }
        if let Some(range) = coverage.first_uncovered(plan) {
            self.partial = Some(crate::domain::source::SourceSpan::at(
                input.source,
                range.start,
                range.end,
            ));
        }
        for witness in &damaged {
            let tree = replay(self, &mut buffer, witness)?;
            extract(self, &buffer, tree)?;
        }
        views.extend(damaged);
        reducer.finish()?;
        self.selection = Some(Selection {
            digest,
            language,
            views,
            original: input.expansion.is_none(),
        });
        Ok(())
    }
}
