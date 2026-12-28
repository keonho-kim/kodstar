// Purpose: 검증된 AST의 반복 순회·중첩 문맥과 취소 경계.
// Pattern: Tree Visitor.
// Usage: 언어별 입력 준비 후 parser 진입점이 호출.
// Related: crates/kodstar-core/src/infrastructure/parse/mod.rs, crates/kodstar-core/src/infrastructure/parse/declarations.rs.

use super::{Context, Extractor, ParseSyntax, SyntaxConfig, conditional, recovery};
use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, ErrorKind, Result};
use crate::domain::facts::Fact;
use crate::domain::languages::Language;
use std::path::Path;

pub(super) struct Input<'a> {
    pub expansion: Option<&'a super::cxx::expansion::Expansion<'a>>,
    pub syntax: ParseSyntax<'a>,
    pub path: &'a Path,
    pub source: &'a [u8],
    pub projection: Option<&'a conditional::Projection<'a>>,
}

impl Input<'_> {
    pub(super) fn extract(
        &self,
        tree: &tree_sitter::Tree,
        limit: usize,
        cancel: &Cancellation,
        emit: &mut dyn FnMut(Fact) -> Result<()>,
    ) -> Result<()> {
        let language = self.syntax.language;
        let mut extractor = Extractor {
            language,
            source: self.source,
            cancel,
            config: SyntaxConfig::for_language(language),
            next: 0,
            file_namespace: None,
            lisp_package: None,
            swift_manifest: language == Language::Swift
                && self.path.file_name().is_some_and(|n| n == "Package.swift"),
            cxx_header: matches!(language, Language::C | Language::Cpp)
                && crate::infrastructure::languages::is_header(self.path),
            native_directives: false,
            enum_rules: Default::default(),
            expansion: self.expansion,
            ejs_server: self.syntax.ejs_server,
            htmx: memchr::memmem::find(self.source, b"hx-").is_some(),
            hono_contexts: std::collections::BTreeSet::new(),
            original_source: self.syntax.original_source,
            projection: self.projection,
            fact_limit: limit,
            emit,
        };
        extractor.walk(tree, cancel)
    }
}

impl Extractor<'_> {
    pub(super) fn walk(&mut self, tree: &tree_sitter::Tree, cancel: &Cancellation) -> Result<()> {
        let initial = Context::default();
        let mut contexts = vec![(None, initial, false)];
        let root = tree.root_node();
        let clean = !root.has_error();
        let plain_rust = clean && self.language == Language::Rust && self.projection.is_none();
        let mut cursor = root.walk();
        let mut kinds = super::syntax::Kinds::new();
        let mut steps = 0usize;
        loop {
            if contexts.len() > 1024 {
                return Err(Error::new(
                    ErrorKind::Limit,
                    "syntax nesting exceeds 1024 levels",
                ));
            }
            if steps.is_multiple_of(128) {
                cancel.check()?;
            }
            steps += 1;
            let node = cursor.node();
            // Unnamed leaves cannot add facts or pass context to a child.
            // Damaged trees still apply the recovery policy to every node.
            if plain_rust && node.is_named() && node.child_count() == 0 {
                // Rust declarations and scopes have children. Leaf references
                // (including type identifiers and comments) borrow their parent.
                let (parent, context, _) = contexts
                    .last()
                    .ok_or_else(|| Error::operation("missing extraction context"))?;
                self.references(node, kinds.get(node), context, *parent)?;
            } else if !clean || node.is_named() || node.child_count() != 0 {
                let (parent_node, parent, opaque) = contexts
                    .last()
                    .ok_or_else(|| Error::operation("missing extraction context"))?
                    .clone();
                let action = if parent_node.is_some_and(|p| self.inactive_branch(p, node)) {
                    recovery::Action::Skip
                } else if clean {
                    recovery::Action::Enter
                } else {
                    let special =
                        (node.has_error() || opaque) && self.special_definition(node)?.is_some();
                    recovery::action(node, &self.config, opaque, special)
                };
                let (current, parent_node, opaque) = match action {
                    recovery::Action::Enter | recovery::Action::HeaderOnly => (
                        self.enter(
                            node,
                            kinds.get(node),
                            parent,
                            parent_node,
                            contexts.len() == 2 || parent_node.is_none(),
                        )?,
                        Some(node),
                        false,
                    ),
                    recovery::Action::Transparent | recovery::Action::Skip => {
                        (parent, parent_node, true)
                    }
                };
                if !matches!(
                    action,
                    recovery::Action::Skip | recovery::Action::HeaderOnly
                ) && cursor.goto_first_child()
                {
                    contexts.push((parent_node, current, opaque));
                    continue;
                }
            }
            loop {
                if cursor.goto_next_sibling() {
                    break;
                }
                if !cursor.goto_parent() {
                    return Ok(());
                }
                contexts.pop();
            }
        }
    }
}
