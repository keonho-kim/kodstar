// Purpose: 언어가 정의한 입력 표현을 원본 길이·줄 경계를 보존해 준비.
// Pattern: Source Adapter.
// Usage: parser 진입점과 session이 문법 호환 입력을 요청.
// Related: crates/kodstar-core/src/infrastructure/parse/mod.rs, crates/kodstar-core/src/infrastructure/parse/input/kotlin.rs.

pub(super) mod encoding;
mod erlang;
pub(super) mod kotlin;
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
        if language == Language::Erlang
            && tree.root_node().has_error()
            && let Some((prepared, lines)) =
                erlang::prepare(&tree, source, self.fact_limit, cancel)?
        {
            tree = self.parse_candidate(grammar, path, &prepared, cancel)?;
            self.notes = lines;
        }
        if language == Language::Erlang {
            erlang::fragments(&tree, &mut self.notes, self.fact_limit, cancel)?;
        }
        if matches!(language, Language::C | Language::Cpp) {
            return self.repair_native(language, grammar, path, source, tree, cancel);
        }
        Ok((tree, Cow::Borrowed(source)))
    }
}
