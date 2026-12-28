// Purpose: 원문 디코딩·구문 그래프의 추출 진입점.
// Pattern: Parser Pipeline.
// Usage: worker와 format adapter가 같은 파일 수명의 ParseSession을 호출.
// Related: crates/kodstar-core/src/infrastructure/parse/session.rs, crates/kodstar-core/src/infrastructure/parse/recovery.rs, crates/kodstar-core/src/infrastructure/parse/conditional/mod.rs.

use super::{ParseSession, ParseSyntax, conditional, file_root, input, validation, walk};
use crate::domain::{
    cancellation::Cancellation, diagnostics::Result, facts::Fact, languages::Language,
};
use std::path::Path;
use tree_sitter::Tree;

impl ParseSession {
    pub(crate) fn extract(
        &mut self,
        language: Language,
        path: &Path,
        source: &[u8],
        cancel: &Cancellation,
        emit: &mut dyn FnMut(Fact) -> Result<()>,
    ) -> Result<()> {
        let decoded = input::encoding::Source::read(language, source, self.fact_limit, cancel)?;
        if let Some(decoded) = decoded {
            let earlier = self.partial.take();
            let result =
                self.extract_utf8(language, path, &decoded.bytes, cancel, &mut |mut fact| {
                    decoded.restore(&mut fact);
                    emit(fact)
                });
            self.remap_partial(earlier, |span| decoded.restore_span(span));
            return result;
        }
        self.extract_utf8(language, path, source, cancel, emit)
    }

    fn extract_utf8(
        &mut self,
        language: Language,
        path: &Path,
        source: &[u8],
        cancel: &Cancellation,
        emit: &mut dyn FnMut(Fact) -> Result<()>,
    ) -> Result<()> {
        self.extract_with_syntax(
            ParseSyntax {
                language,
                jsx: false,
                ejs_server: false,
                original_source: None,
            },
            path,
            source,
            cancel,
            emit,
        )
    }

    pub(crate) fn extract_with_syntax(
        &mut self,
        syntax: ParseSyntax<'_>,
        path: &Path,
        source: &[u8],
        cancel: &Cancellation,
        emit: &mut dyn FnMut(Fact) -> Result<()>,
    ) -> Result<()> {
        let grammar = if syntax.language == Language::TypeScript && syntax.jsx {
            tree_sitter_typescript::LANGUAGE_TSX.into()
        } else {
            crate::infrastructure::languages::grammar(syntax.language, path)?
        };
        // A large incremental file can overflow the fact replay window.
        // Its already validated original needs only the selected branch trees.
        if matches!(syntax.language, Language::C | Language::Cpp)
            && syntax.original_source.is_none()
            && self
                .selection
                .as_ref()
                .is_some_and(|s| s.matches_original(syntax.language, source))
            && let Some(plan) =
                conditional::Plan::new(syntax.language, source, self.fact_limit, cancel)?
        {
            let input = walk::Input {
                syntax,
                path,
                source,
                projection: None,
                expansion: None,
            };
            return self.extract_conditional(input, &grammar, &plan, cancel, emit);
        }
        let masked = match syntax.language {
            Language::Kotlin => input::kotlin::prepare(source, cancel)?,
            _ => std::borrow::Cow::Borrowed(source),
        };
        let tree = self.parse_candidate(&grammar, path, &masked, cancel)?;
        let (tree, _) = self.repair_tree(syntax.language, &grammar, path, &masked, tree, cancel)?;
        drop(masked);
        if syntax.language == Language::TypeScript {
            input::typescript::validate(&tree, source, path, cancel)?;
        }
        if let Some(original) = syntax.original_source {
            if original.len() != source.len() {
                return Err(crate::domain::diagnostics::Error::operation(
                    "original and masked source ranges differ",
                ));
            }
            validation::validate_rendered_names(&tree, original, path, cancel)?;
        }
        if matches!(syntax.language, Language::C | Language::Cpp)
            && let Some(expansion) =
                super::cxx::expansion::prepare(&tree, source, self.fact_limit, cancel)?
        {
            let bytes = &expansion.bytes;
            let projected = self.parse_candidate(&grammar, path, bytes, cancel)?;
            // Never replace a clean parse with a damaged view. If the original
            // also has errors, run conditional recovery on the rewritten source.
            if !projected.root_node().has_error() || tree.root_node().has_error() {
                drop(tree);
                let input = walk::Input {
                    syntax,
                    path,
                    source: bytes,
                    projection: None,
                    expansion: Some(&expansion),
                };
                let prior = self.partial.take();
                let result =
                    self.extract_tree(input, &grammar, projected, cancel, &mut |mut fact| {
                        expansion.restore(&mut fact);
                        emit(fact)
                    });
                self.remap_partial(prior, |span| expansion.original(span));
                return result;
            }
        }
        let input = walk::Input {
            expansion: None,
            syntax,
            path,
            source,
            projection: None,
        };
        self.extract_tree(input, &grammar, tree, cancel, emit)
    }

    fn extract_tree(
        &mut self,
        input: walk::Input<'_>,
        grammar: &tree_sitter::Language,
        tree: Tree,
        cancel: &Cancellation,
        emit: &mut dyn FnMut(Fact) -> Result<()>,
    ) -> Result<()> {
        if tree.root_node().has_error() {
            match conditional::Plan::new(
                input.syntax.language,
                input.source,
                self.fact_limit,
                cancel,
            ) {
                Ok(Some(plan)) => {
                    drop(tree);
                    return self.extract_conditional(input, grammar, &plan, cancel, emit);
                }
                Err(error) if error.input.is_none() => return Err(error),
                _ => {}
            }
            self.record_partial(&tree);
        }
        file_root(input.path, input.source, emit)?;
        input.extract(&tree, self.fact_limit, cancel, emit)
    }
}
