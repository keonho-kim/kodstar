// Purpose: C/C++ callable declarations and C tag aliases.
// Pattern: Simple Module.
// Usage: Language dispatch invokes these syntax rules.
// Related: crates/kodstar-core/src/infrastructure/parse/forms.rs.

use crate::domain::diagnostics::Result;
use crate::domain::languages::Language;
use crate::domain::relations::RelationKind;
use crate::domain::symbols::SymbolKind;
use crate::infrastructure::parse::definitions::Declaration;
use crate::infrastructure::parse::syntax::name_node;
use crate::infrastructure::parse::{Context, Extractor, child_kind, span, text};
use tree_sitter::Node;

impl Extractor<'_> {
    pub(in crate::infrastructure::parse) fn c_tag_alias(
        &mut self,
        node: Node<'_>,
        context: &mut Context,
    ) -> Result<()> {
        if node.has_error() {
            return Ok(());
        }
        let Some(ty) = node.child_by_field_name("type") else {
            return Ok(());
        };
        let tag = if ty.kind() == "type_identifier" {
            ty
        } else if let Some(tag) = Some(ty)
            .filter(|ty| {
                matches!(
                    ty.kind(),
                    "struct_specifier" | "union_specifier" | "enum_specifier"
                )
            })
            .and_then(|ty| ty.child_by_field_name("name"))
        {
            tag
        } else {
            return Ok(());
        };
        let mut cursor = node.walk();
        let mut declarations = node.children_by_field_name("declarator", &mut cursor);
        let Some(alias) = declarations
            .next()
            .filter(|n| n.kind() == "type_identifier")
        else {
            return Ok(());
        };
        if declarations.next().is_some() {
            return Ok(());
        }
        // The tag and typedef live in the enclosing scope. Visiting the
        // tag's body under the alias would change ownership of its fields.
        context.declaration_name = Some((alias.start_byte(), alias.end_byte()));
        let name = text(alias, self.source);
        if name == text(tag, self.source) {
            return Ok(());
        }
        let alias = self.define(
            node,
            context.clone(),
            Declaration {
                function: false,
                arrow: false,
                special: Some((self.bounded_text(name)?, SymbolKind::Type)),
            },
        )?;
        self.usage(
            &alias,
            self.reference_text(tag)?,
            RelationKind::UsesType,
            span(tag),
        )
    }

    pub(in crate::infrastructure::parse) fn cxx_definition(
        &self,
        node: Node<'_>,
    ) -> Result<Option<(String, SymbolKind)>> {
        if self.language == Language::C
            && let Some(arg) = super::macros::wrappers::block_argument(node, self.source)
            && let Some(name) = node.child_by_field_name("function")
        {
            // Label the source site without publishing a guessed linker name.
            let label = self.bounded_text(text(name, self.source))?;
            return Ok(Some((format!("{label}: {arg}"), SymbolKind::Function)));
        }
        if self.language == Language::Cpp
            && node.kind() == "macro_block"
            && super::macros::wrappers::block_parent(node)
                .is_some_and(|p| matches!(p.kind(), "translation_unit" | "declaration_list"))
            && let Some(name) = node.child_by_field_name("function")
            && let label = text(name, self.source)
            && let Some(args) = node.child_by_field_name("arguments")
            && !args.has_error()
        {
            use super::preprocessor::contracts;
            let raw = text(args, self.source);
            if contracts::google_test(label)
                && raw.len() <= 512
                && let Some((suite, case)) = raw
                    .strip_prefix('(')
                    .and_then(|s| s.strip_suffix(')'))
                    .and_then(|s| s.split_once(','))
                && super::macros::wrappers::identifier(suite.trim())
                && super::macros::wrappers::identifier(case.trim())
            {
                return Ok(Some((
                    format!("{label}: {}.{}", suite.trim(), case.trim()),
                    SymbolKind::Function,
                )));
            }
            let mut cursor = args.walk();
            if (contracts::catch_test(label) || label == "DOCTEST_TEST_CASE")
                && let Some(title) = args
                    .named_children(&mut cursor)
                    .take(2)
                    .find_map(|arg| test_title(arg, self.source))
                && (1..=512).contains(&title.len())
                && !title.chars().any(char::is_control)
            {
                return Ok(Some((format!("{label}: {title}"), SymbolKind::Function)));
            }
        }
        if node.kind() == "type_definition"
            && !node.has_error()
            && let Some(decl) = node.child_by_field_name("declarator")
            && decl.kind() == "function_declarator"
            && let Some(name) = decl.child_by_field_name("declarator")
            && name.kind() == "type_identifier"
        {
            return Ok(Some((
                self.bounded_text(text(name, self.source))?,
                SymbolKind::Type,
            )));
        }
        if self.projection.is_none()
            && let Some(name) = super::macros::wrappers::function(node, self.source)
        {
            return Ok(Some((self.bounded_text(name)?, SymbolKind::Function)));
        }
        if self.language == Language::Cpp
            && node.kind() == "function_definition"
            && let Some(name) = super::declarators::declarator(node)
                .and_then(super::declarators::callable_name)
                .filter(|n| n.kind() == "qualified_identifier")
        {
            return Ok(Some((
                self.bounded_text(text(super::declarators::leaf(name), self.source))?,
                SymbolKind::Method,
            )));
        }
        if matches!(node.kind(), "declaration" | "field_declaration")
            && let Some(declarator) = super::declarators::declarator(node)
            && let Some(name) = name_node(declarator)
        {
            return Ok(Some((
                self.bounded_text(text(name, self.source))?,
                if node.kind() == "field_declaration" {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                },
            )));
        }
        Ok(None)
    }
}

fn test_title<'a>(arg: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    match arg.kind() {
        "string_literal" => text(arg, source).strip_prefix('"')?.strip_suffix('"'),
        "raw_string_literal" => {
            child_kind(arg, &["raw_string_content"]).map(|content| text(content, source))
        }
        _ => None,
    }
}
