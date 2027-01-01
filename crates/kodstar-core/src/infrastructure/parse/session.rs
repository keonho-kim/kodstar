// Purpose: parser 자원·grammar ABI·취소와 입력 문맥 힌트의 수명 소유.
// Pattern: Parser Adapter.
// Usage: 분석 worker·format adapter가 session을 만들고 AST 추출에 빌림.
// Related: crates/kodstar-core/src/infrastructure/parse/mod.rs, crates/kodstar-core/src/infrastructure/parse/validation.rs.

use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, Result, SourceNote};
use crate::domain::languages::Language;
use crate::infrastructure::parse::validation;
use std::ops::ControlFlow;
use std::path::Path;
use tree_sitter::{ParseOptions, Parser};

#[cfg(test)]
mod tests;

pub(crate) struct ParseSession {
    parser: Parser,
    pub(in crate::infrastructure) fact_limit: usize,
    replay: Replay,
    pub(super) selection: Option<super::conditional::Selection>,
    tree: Option<(tree_sitter::Language, blake3::Hash, tree_sitter::Tree)>,
    pub(crate) notes: Vec<SourceNote>,
    pub(crate) partial: Option<crate::domain::source::SourceSpan>,
}

enum Replay {
    Disabled,
    Remember,
    Recorded,
    Ready,
}

#[derive(Clone, Copy)]
pub(crate) struct ParseSyntax<'a> {
    pub language: Language,
    pub jsx: bool,
    pub ejs_server: bool,
    /// Original bytes for a mask that retains the same byte ranges.
    pub original_source: Option<&'a [u8]>,
}

impl ParseSession {
    pub(crate) fn new(fact_limit: usize) -> Self {
        Self {
            parser: Parser::new(),
            // Embedded adapters remove a short synthetic qualifier before applying the final fact budget.
            fact_limit: fact_limit.saturating_add(128),
            replay: Replay::Disabled,
            selection: None,
            tree: None,
            notes: Vec::new(),
            partial: None,
        }
    }

    pub(crate) fn begin_file(&mut self, replay: bool) {
        self.selection = None;
        self.notes.clear();
        self.partial = None;
        self.tree = None;
        self.replay = if replay {
            Replay::Remember
        } else {
            Replay::Disabled
        };
    }

    pub(crate) fn replay(&mut self) {
        self.replay = if self.tree.is_some() {
            Replay::Ready
        } else {
            Replay::Disabled
        };
    }

    pub(crate) fn end_file(&mut self) {
        self.selection = None;
        self.reset_syntax();
    }

    pub(super) fn reset_syntax(&mut self) {
        self.tree = None;
        self.replay = Replay::Disabled;
    }

    pub(crate) fn parse_tree(
        &mut self,
        grammar: &tree_sitter::Language,
        path: &Path,
        source: &[u8],
        cancel: &Cancellation,
    ) -> Result<tree_sitter::Tree> {
        let tree = self.parse_candidate(grammar, path, source, cancel)?;
        validation::validate(&tree, path, cancel)?;
        Ok(tree)
    }

    pub(super) fn parse_candidate(
        &mut self,
        grammar: &tree_sitter::Language,
        path: &Path,
        source: &[u8],
        cancel: &Cancellation,
    ) -> Result<tree_sitter::Tree> {
        cancel.check()?;
        let digest = if matches!(self.replay, Replay::Remember | Replay::Ready) {
            Some(blake3::hash(source))
        } else {
            None
        };
        if matches!(self.replay, Replay::Ready) {
            self.replay = Replay::Disabled;
            if let Some((language, previous, tree)) = self.tree.take()
                && language == *grammar
                && Some(previous) == digest
            {
                return Ok(tree);
            }
        }
        // A second AST in the preliminary pass disables retention before parsing it.
        if matches!(self.replay, Replay::Recorded) {
            self.reset_syntax();
        }
        self.parser
            .set_language(grammar)
            .map_err(|error| Error::caused_by("incompatible grammar ABI", error))?;
        let mut progress = |_: &tree_sitter::ParseState| {
            if cancel.is_cancelled() {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        };
        let tree = self.parser.parse_with_options(
            &mut |offset, _| &source[offset.min(source.len())..],
            None,
            Some(ParseOptions::new().progress_callback(&mut progress)),
        );
        cancel.check()?;
        let tree = tree
            .ok_or_else(|| Error::operation(format!("parser did not finish {}", path.display())))?;
        // Tree-sitter consumes bytes. A non-UTF8 copyright notice has no
        // bearing on identifier spelling. Never guess the encoding of code.
        let mut offset = 0;
        while let Err(error) = simdutf8::compat::from_utf8(&source[offset..]) {
            cancel.check()?;
            let at = offset + error.valid_up_to();
            if let Some(token) = tree.root_node().descendant_for_byte_range(at, at + 1)
                && matches!(token.kind(), "comment" | "line_comment" | "block_comment")
                && !token.has_error()
                && token.end_byte() > at
                && !source[token.byte_range()].contains(&0)
            {
                offset = token.end_byte();
                continue;
            }
            return Err(Error::input(
                "source_encoding_error",
                format!("non-UTF-8 source {} at byte {at}", path.display()),
                None,
            ));
        }
        if matches!(self.replay, Replay::Remember) && !tree.root_node().has_error() {
            self.tree = Some((
                grammar.clone(),
                digest.ok_or_else(|| Error::operation("missing replay digest"))?,
                tree.clone(),
            ));
            self.replay = Replay::Recorded;
        }
        Ok(tree)
    }
}
