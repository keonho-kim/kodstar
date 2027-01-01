// Purpose: C/C++ 구문 보정 순서와 단일 트리의 수명을 관리한다.
// Pattern: Parser Adapter.
// Usage: 입력 모듈이 원본 또는 조건부 투영의 트리를 전달한다.
// Related: crates/kodstar-core/src/infrastructure/parse/input/mod.rs, crates/kodstar-core/src/infrastructure/parse/cxx/repair/markers.rs.

mod declaration;
mod definitions;
mod discard;
mod evidence;
mod headers;
mod markers;
mod ranges;
mod types;
mod validation;

use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, ErrorKind, Result, SourceNote};
use crate::domain::languages::Language;
use crate::infrastructure::parse::ParseSession;
use std::path::Path;

impl ParseSession {
    pub(in crate::infrastructure::parse) fn repair_native<'src>(
        &mut self,
        language: Language,
        grammar: &tree_sitter::Language,
        path: &Path,
        source: &'src [u8],
        mut tree: tree_sitter::Tree,
        cancel: &Cancellation,
    ) -> Result<(tree_sitter::Tree, std::borrow::Cow<'src, [u8]>)> {
        let mut prepared = std::borrow::Cow::Borrowed(source);
        let mut changed = false;
        if tree.root_node().has_error() {
            changed = headers::repair_typedefs(&tree, &mut prepared, cancel)?;
            if language == Language::C {
                changed |= declaration::project(&tree, source, &mut prepared, cancel)?;
            }
        }
        if changed {
            drop(tree);
            tree = self.parse_candidate(grammar, path, &prepared, cancel)?;
        }
        for _ in 0..8 {
            if !tree.root_node().has_error()
                && !(language == Language::Cpp
                    && headers::has_macro_functions(&tree, &prepared, cancel)?)
            {
                break;
            }
            if language == Language::C
                && declaration::project(&tree, source, &mut prepared, cancel)?
            {
                drop(tree);
                tree = self.parse_candidate(grammar, path, &prepared, cancel)?;
                continue;
            }
            let mut markers =
                match markers::prepare(&tree, &prepared, source, self.fact_limit / 4, cancel) {
                    Ok(markers) => markers,
                    Err(error) if error.kind == crate::domain::diagnostics::ErrorKind::Limit => {
                        // A budget exit before any edit still owns the original AST.
                        // Edited trees cannot serve as evidence for the original text.
                        if matches!(prepared, std::borrow::Cow::Owned(_)) {
                            drop(tree);
                            tree = self.parse_candidate(grammar, path, source, cancel)?;
                        }
                        validation::validate_original(&tree, path, source, cancel)?;
                        // The caller still has conditional recovery available.
                        // Report only errors in the tree actually extracted.
                        return Ok((tree, std::borrow::Cow::Borrowed(source)));
                    }
                    Err(error) => return Err(error),
                };
            markers.retain(|marker| prepared[marker.offset] != marker.byte);
            if markers.is_empty() {
                break;
            }
            for marker in markers {
                prepared.to_mut()[marker.offset] = marker.byte;
            }
            // Macro recovery can change how a distant template argument is
            // classified. Do not reuse ambiguous subtrees of the damaged parse.
            drop(tree);
            tree = self.parse_candidate(grammar, path, &prepared, cancel)?;
        }
        if tree.root_node().has_error()
            && let Some(repair) = discard::Discard::damaged(&tree, &prepared)
        {
            drop(tree);
            prepared.to_mut()[repair.end] = b';';
            tree = self.parse_candidate(grammar, path, &prepared, cancel)?;
            if repair.restored(&tree) {
                let note = SourceNote::RecoveredDiscard(repair.line);
                if let Err(position) = self.notes.binary_search(&note) {
                    if self.notes.len() >= self.fact_limit / size_of::<SourceNote>() {
                        return Err(Error::new(
                            ErrorKind::Limit,
                            "source diagnostic budget exceeded",
                        ));
                    }
                    self.notes.insert(position, note);
                }
            } else {
                // Keep the original error if the edit does not completely
                // restore an isolated statement in this configuration.
                drop(tree);
                prepared.to_mut()[repair.end] = b')';
                tree = self.parse_candidate(grammar, path, &prepared, cancel)?;
            }
        }
        validation::validate_original(&tree, path, source, cancel)?;
        Ok((tree, prepared))
    }
}
