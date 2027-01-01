// Purpose: 언어가 정의한 입력 표현을 원본 길이·줄 경계를 보존해 준비.
// Pattern: Source Adapter.
// Usage: parser 진입점과 session이 문법 호환 입력을 요청.
// Related: crates/kodstar-core/src/infrastructure/parse/mod.rs, crates/kodstar-core/src/infrastructure/parse/input/kotlin.rs.

pub(super) mod encoding;
mod erlang;
mod expressions;
pub(super) mod kotlin;
pub(super) mod swift;
pub(super) mod typescript;

use super::ParseSession;
use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::Result;
use crate::domain::languages::Language;
use std::borrow::Cow;
use std::path::Path;

impl ParseSession {
    pub(in crate::infrastructure::parse) fn repair_tree<'src>(
        &mut self,
        language: Language,
        grammar: &tree_sitter::Language,
        path: &Path,
        source: &'src [u8],
        mut tree: tree_sitter::Tree,
        cancel: &Cancellation,
    ) -> Result<(tree_sitter::Tree, Cow<'src, [u8]>)> {
        if tree.root_node().has_error()
            && matches!(language, Language::Go | Language::TypeScript)
            && let Some(prepared) = expressions::prepare(language, &tree, source, cancel)?
        {
            drop(tree);
            tree = self.parse_candidate(grammar, path, &prepared, cancel)?;
            if !expressions::valid(language, &tree, source, &prepared, cancel)? {
                drop(tree);
                tree = self.parse_candidate(grammar, path, source, cancel)?;
            }
        }
        if language == Language::Erlang
            && tree.root_node().has_error()
            && let Some((prepared, lines)) =
                erlang::prepare(&tree, source, self.fact_limit, cancel)?
        {
            tree = self.parse_candidate(grammar, path, &prepared, cancel)?;
            self.notes = lines;
        }
        if matches!(language, Language::C | Language::Cpp) {
            return self.repair_native(language, grammar, path, source, tree, cancel);
        }
        Ok((tree, Cow::Borrowed(source)))
    }
}

// These classifications apply only when the entire input is non-executable.
// They preserve the syntax failure and never suppress surrounding statements.
pub(super) fn gap(language: Language, source: &[u8]) -> Option<crate::domain::diagnostics::Gap> {
    use crate::domain::diagnostics::Gap;
    let text = source.trim_ascii();
    match language {
        Language::JavaScript
            if text.starts_with(b"###")
                && text.ends_with(b"###")
                && text.len() > 6
                && text[3..text.len() - 3].iter().all(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b' ' | b'\t' | b'-' | b'_')
                }) =>
        {
            Some(Gap::Marker)
        }
        Language::Php => {
            let rest = text.strip_prefix(b"<?php")?.trim_ascii_start();
            let tail = rest.strip_prefix(b");")?.trim_ascii_start();
            (tail.is_empty() || tail.starts_with(b"//") && !tail.contains(&b'\n'))
                .then_some(Gap::Delimiter)
        }
        _ => None,
    }
}
