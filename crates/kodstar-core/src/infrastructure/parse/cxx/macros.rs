// Purpose: C/C++ 매크로의 정의·해제 순서와 미확정 구조적 사용을 구분한다.
// Pattern: Syntax Adapter.
// Usage: 구문 순회가 전처리 지시문과 매크로 경계를 방문할 때 호출한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/macros/mod.rs, crates/kodstar-core/src/infrastructure/parse/cxx/macros/wrappers.rs.

pub(super) mod annotations;
mod blocks;
mod forward;
mod headers;
mod invocations;
pub(super) mod wrappers;

use super::super::{Context, Extractor, span, text};
use crate::domain::diagnostics::Result;
use crate::domain::facts::{Binding, Definition, Fact, Scope};
use crate::domain::relations::RelationKind;
use crate::domain::source::SourceSpan;
use crate::domain::symbols::SymbolKind;
use tree_sitter::Node;

impl Extractor<'_> {
    pub(in crate::infrastructure::parse) fn cxx_macro(
        &mut self,
        node: Node<'_>,
        context: &Context,
    ) -> Result<()> {
        if self.expansion.is_some() {
            self.expansion_reference(node, context)?;
        }
        if matches!(
            node.kind(),
            "preproc_def" | "preproc_function_def" | "preproc_include"
        ) {
            self.native_directives = true;
        }
        if self.language == crate::Language::C
            && matches!(node.kind(), "preproc_ifdef" | "preproc_if")
        {
            self.header_choice(node, context)?;
        }
        if node.kind() == "preproc_include" {
            self.enum_rules.clear();
            return Ok(());
        }
        if matches!(node.kind(), "preproc_def" | "preproc_function_def") {
            if let Some(name) = node.child_by_field_name("name")
                && !name.is_missing()
            {
                let spelling = text(name, self.source);
                self.enum_rules
                    .define(spelling, node, self.source, context, self.fact_limit);
                self.macro_definition(node, spelling, context)?;
            }
            return Ok(());
        }
        if node.kind() == "preproc_call" {
            if let Some(directive) = node.child_by_field_name("directive")
                && text(directive, self.source)
                    .trim_start_matches('#')
                    .trim_ascii()
                    == "undef"
                && let Some(arg) = node.child_by_field_name("argument")
                && let Some(name) = text(arg, self.source)
                    .trim_ascii_start()
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .next()
                && wrappers::identifier(name)
            {
                self.enum_rules.remove(name);
                self.macro_binding(node, name, "native_macro_undef", None, context)?;
            } else {
                // Nonstandard include and push/pop directives may change bindings.
                self.enum_rules.clear();
            }
            return Ok(());
        }
        let name = if matches!(
            node.kind(),
            "macro_signature" | "macro_init_attribute" | "macro_initializer_value"
        ) || node.grammar_name() == "modifier_identifier"
            || node.kind() == "type_qualifier"
                && node
                    .named_child(0)
                    .is_none_or(|child| child.kind() != "type_qualifier")
                && text(node, self.source)
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        {
            Some(node)
        } else if node.kind() == "macro_literal_type"
            && node
                .parent()
                .is_some_and(|p| p.kind() == "compound_literal_expression")
        {
            node.child_by_field_name("name")
        } else if matches!(
            node.kind(),
            "macro_block"
                | "macro_group"
                | "macro_control"
                | "macro_declaration"
                | "macro_statement"
                | "macro_type"
                | "macro_attribute"
                | "macro_decorator"
                | "macro_enumerator"
                | "macro_enum_gap"
                | "macro_field_type"
                | "macro_suffix"
        ) {
            node.child_by_field_name("function")
                .or_else(|| node.child_by_field_name("name"))
        } else {
            None
        };
        let Some(name) = name else {
            return Ok(());
        };
        let spelling = text(name, self.source);
        let expanded =
            node.kind() == "macro_enumerator" && self.generated_cases(node, spelling, context)?;
        if matches!(node.kind(), "macro_enumerator" | "macro_signature") {
            self.macro_binding(name, spelling, "native_type_requirement", None, context)?;
        } else if node.kind() == "macro_enum_gap"
            || node.kind() != "type_qualifier"
                && spelling.bytes().any(|byte| byte.is_ascii_lowercase())
        {
            self.macro_binding(name, spelling, "native_macro_requirement", None, context)?;
        }
        let mut expression = String::new();
        self.append_signature(&mut expression, &["@native-macro:", spelling])?;
        let block_key = (self.language == crate::Language::C
            && wrappers::block_argument(node, self.source).is_some())
        .then(|| expression.clone());
        let marker = annotations::site(node, self.source);
        let marker_key = block_key.is_none().then(|| expression.clone());
        self.usage(context, expression, RelationKind::References, span(name))?;
        if expanded || node.kind() == "macro_attribute" {
            // An enum entry cannot introduce a scope around later functions.
            return Ok(());
        }
        let (affected, outer) = affected_range(node);
        (self.emit)(Fact::Binding(Binding {
            scope: 0,
            name: "<native-macro-context>".into(),
            target: None,
            type_name: if outer {
                marker_key
            } else {
                marker_key.or_else(|| {
                    block_key
                        .as_ref()
                        .and(context.condition.as_deref())
                        .map(str::to_owned)
                })
            },
            // Several decorators may affect the same declaration. Retain
            // their distinct token positions without storing argument text.
            module: block_key.or_else(|| {
                (name.start_byte() > affected.start_byte)
                    .then(|| format!("@site:{}", name.start_byte() - affected.start_byte))
            }),
            imported_name: if outer {
                Some("outer".into())
            } else {
                marker.map(str::to_owned)
            },
            kind: "native_macro_context",
            span: affected,
        }))
    }

    fn macro_definition(&mut self, node: Node<'_>, name: &str, context: &Context) -> Result<()> {
        self.cancel.check()?;
        let name = self.bounded_text(name)?;
        let id = self.allocate()?;
        // The preprocessor namespace is file-wide, even inside a function.
        // Do not install an ordinary function/type binding for this symbol.
        (self.emit)(Fact::Scope(Scope {
            local_id: id,
            parent: Some(0),
            span: span(node),
        }))?;
        (self.emit)(Fact::Definition(Definition {
            local_id: id,
            owner: Some(0),
            scope: 0,
            name: name.clone(),
            qualified_name: name.clone(),
            kind: SymbolKind::Macro,
            signature: String::new(),
            condition: context.condition.as_deref().map(str::to_owned),
            span: span(node),
            exported: false,
        }))?;
        let kind = if node.kind() == "preproc_function_def" {
            "native_macro_definition"
        } else {
            "native_macro_object"
        };
        self.macro_binding(node, &name, kind, Some(id), context)
    }

    fn macro_binding(
        &mut self,
        node: Node<'_>,
        name: &str,
        kind: &'static str,
        target: Option<u32>,
        context: &Context,
    ) -> Result<()> {
        let mut spelling = String::new();
        self.append_signature(&mut spelling, &["@native-macro:", name])?;
        let opaque = target.is_some()
            && node.child_by_field_name("value").is_some_and(|value| {
                value.end_byte() - value.start_byte() > 4096
                    || text(value, self.source).contains('#')
            });
        (self.emit)(Fact::Binding(Binding {
            scope: 0,
            name: spelling,
            target,
            // Object-like replacement identifiers may contain configuration
            // values. Only match their digest against indexed callable names.
            module: target.and_then(|_| forward::target(node, self.source)).map(
                |(callee, arity)| {
                    let hash = blake3::hash(callee.as_bytes()).to_hex();
                    let arity = arity.map_or_else(|| "*".into(), |n| n.to_string());
                    format!("{hash}:{arity}")
                },
            ),
            // A reset immediately followed by the same definition in the
            // very same branch is atomic for all later uses. Do not infer
            // this across an intervening include or preprocessor branch.
            imported_name: if kind == "native_macro_undef"
                && let Some(next) = node.next_named_sibling()
                && matches!(next.kind(), "preproc_def" | "preproc_function_def")
                && !next.has_error()
                && self.source[node.end_byte()..next.start_byte()]
                    .iter()
                    .all(u8::is_ascii_whitespace)
                && next
                    .child_by_field_name("name")
                    .is_some_and(|n| text(n, self.source) == name)
            {
                Some("adjacent-redefinition".into())
            } else if opaque
                && kind == "native_macro_definition"
                && headers::plain(node, self.source)
            {
                Some("function-header".into())
            } else if target.is_some()
                && let Some(role) = annotations::definition(node, self.source)
            {
                Some(role.to_owned())
            } else if opaque {
                Some("opaque".into())
            } else if target.is_some()
                && self.language == crate::Language::C
                && let Some(role) = blocks::boundary(node, self.source)
            {
                Some(role.to_owned())
            } else if kind == "native_macro_object" && self.language == crate::Language::Cpp {
                namespace_boundary(node, self.source).or_else(|| {
                    let value = node.child_by_field_name("value")?;
                    super::arguments::numeric(text(value, self.source).trim_ascii())
                        .map(str::to_owned)
                })
            } else {
                None
            },
            type_name: context.condition.as_deref().map(str::to_owned),
            kind,
            span: span(node),
        }))
    }
}

// A namespace wrapper is distinct from a callable alias. Retain only the
// digest of its one identifier, never replacement text or arbitrary tokens.
fn namespace_boundary(node: Node<'_>, source: &[u8]) -> Option<String> {
    if node.has_error() || node.end_byte() - node.start_byte() > 4096 {
        return None;
    }
    let body = text(node.child_by_field_name("value")?, source).trim_ascii();
    if body == "}" {
        return Some("namespace-close".into());
    }
    let mut tokens = body.strip_suffix('{')?.split_ascii_whitespace();
    if tokens.next()? != "namespace" {
        return None;
    }
    let name = tokens.next()?;
    if tokens.next().is_some() || name.len() > 256 || !wrappers::identifier(name) {
        return None;
    }
    Some(format!(
        "namespace-open:{}",
        blake3::hash(name.as_bytes()).to_hex()
    ))
}

// A statement may introduce a binding for the rest of its block. A
// declaration qualifier can affect its owner including the declaration's
// name. Keep the enclosing region conservative for unknown file directives.
fn affected_range(node: Node<'_>) -> (SourceSpan, bool) {
    let mut region = span(node);
    if matches!(
        node.kind(),
        "macro_block" | "macro_group" | "macro_control" | "macro_enum_gap" | "macro_enumerator"
    ) {
        return (region, false);
    }
    let mut ancestor = node.parent();
    while let Some(parent) = ancestor {
        match parent.kind() {
            "function_definition"
            | "type_definition"
            | "template_declaration"
            | "template_instantiation"
            | "field_declaration"
            | "declaration"
            | "struct_specifier"
            | "class_specifier"
            | "union_specifier" => return (span(parent), false),
            "compound_statement"
            | "declaration_list"
            | "field_declaration_list"
            | "translation_unit" => {
                let limit = span(parent);
                region.end_byte = limit.end_byte;
                region.end_line = limit.end_line;
                region.end_column = limit.end_column;
                return (region, parent.kind() == "translation_unit");
            }
            _ => {}
        }
        ancestor = parent.parent();
    }
    (region, false)
}
