// Purpose: C++ 직접 호출의 리터럴과 명시적 선언으로 확인한 기본형 인자를 기록한다.
// Pattern: Syntax Evidence.
// Usage: C++ 호출 추출 시 선언 서명과 같은 인자 표기를 생성한다.
// Related: crates/kodstar-core/src/infrastructure/parse/references.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/overloads.rs.

mod evidence;
mod scope;
mod templates;

use super::super::{Context, Extractor, span, text};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::Result,
    facts::{Binding, Fact},
};
use tree_sitter::Node;

fn literal(node: Node<'_>, source: &[u8]) -> Option<&'static str> {
    match node.kind() {
        "true" | "false" => Some("bool"),
        "char_literal" if matches!(&source[node.byte_range()],[b'\'',c,b'\''] if c.is_ascii() && *c!=b'\\') => {
            Some("char")
        }
        "number_literal" => {
            let raw = text(node, source);
            numeric(raw)
        }
        _ => None,
    }
}

pub(in crate::infrastructure::parse::cxx) fn numeric(raw: &str) -> Option<&'static str> {
    let digits = raw.strip_prefix('-').unwrap_or(raw);
    if digits.contains('.') {
        let (number, kind) = digits
            .strip_suffix(['f', 'F'])
            .map_or((digits, "double"), |s| (s, "float"));
        let (a, b) = number.split_once('.')?;
        if a.is_empty() && b.is_empty() || !a.bytes().chain(b.bytes()).all(|d| d.is_ascii_digit()) {
            return None;
        }
        return Some(kind);
    }
    // Leave octal, hex, user-defined suffixes and large literals to
    // the compiler. They need the target's conversion rules.
    if digits.len() > 1 && digits.starts_with('0') || !digits.bytes().all(|d| d.is_ascii_digit()) {
        return None;
    }
    raw.parse::<i16>().ok().map(|_| "int")
}

struct Inference<'a> {
    source: &'a [u8],
    cancel: &'a Cancellation,
    remaining: usize,
}

impl Inference<'_> {
    // Bound both sibling scans and recursive alias/template expansion per call.
    fn step(&mut self) -> Option<()> {
        self.remaining = self.remaining.checked_sub(1)?;
        (!self.cancel.is_cancelled()).then_some(())
    }

    fn expression(&mut self, node: Node<'_>, depth: usize) -> Option<&'static str> {
        self.step()?;
        if depth >= 8 || node.has_error() {
            return None;
        }
        match node.kind() {
            "identifier" => self.variable(node, depth + 1),
            "parenthesized_expression" if node.named_child_count() == 1 => {
                self.expression(node.named_child(0)?, depth + 1)
            }
            "call_expression" => self.return_type(node, depth + 1),
            _ => literal(node, self.source),
        }
    }
}

/// Returns a primitive argument list only. Callers still have to prove
/// that exactly one visible, non-dependent declaration matches it.
fn inferred_signature(
    node: Node<'_>,
    source: &[u8],
    cancel: &Cancellation,
) -> Result<Option<String>> {
    let Some(args) = node.child_by_field_name("arguments") else {
        return Ok(None);
    };
    if node.kind() != "call_expression"
        || node.has_error()
        || !node
            .child_by_field_name("function")
            .is_some_and(|c| c.kind() == "identifier" || c.kind() == "field_expression")
        || !(1..=16).contains(&args.named_child_count())
    {
        return Ok(None);
    }
    let mut inference = Inference {
        source,
        cancel,
        remaining: 192,
    };
    let mut signature = String::from("(");
    let mut cursor = args.walk();
    for arg in args.named_children(&mut cursor) {
        let Some(ty) = inference.expression(arg, 0) else {
            cancel.check()?;
            return Ok(None);
        };
        signature.push_str(ty);
        signature.push(',');
    }
    cancel.check()?;
    signature.push(')');
    Ok(Some(signature))
}

// The flag indicates that the canonical spelling needs alias expansion.
fn parameter_signature(
    node: Node<'_>,
    params: Node<'_>,
    source: &[u8],
    cancel: &Cancellation,
) -> Option<(String, bool)> {
    let count = params.named_child_count();
    if node.has_error()
        || !(1..=16).contains(&count)
        || params.child_count() as usize != count * 2 + 1
        || !node.child_by_field_name("declarator").is_some_and(|d| {
            d.kind() == "function_declarator"
                && d.child_by_field_name("declarator")
                    .is_some_and(|n| n.kind() == "identifier")
        })
    {
        return None;
    }
    let mut inference = Inference {
        source,
        cancel,
        remaining: 128,
    };
    let mut signature = String::from("(");
    let mut alias = false;
    let mut cursor = params.walk();
    for param in params.named_children(&mut cursor) {
        if param.kind() != "parameter_declaration"
            || param
                .child_by_field_name("declarator")
                .is_some_and(|n| n.kind() != "identifier")
        {
            return None;
        }
        let ty = param.child_by_field_name("type")?;
        if param.named_child_count()
            != 1 + usize::from(param.child_by_field_name("declarator").is_some())
        {
            return None;
        }
        alias |= ty.kind() == "type_identifier";
        let scalar = inference.scalar(ty, 0)?;
        signature.push_str(scalar);
        signature.push(',');
    }
    signature.push(')');
    Some((signature, alias))
}

impl Extractor<'_> {
    pub(super) fn cpp_parameter_types(
        &mut self,
        node: Node<'_>,
        params: Node<'_>,
        context: &Context,
    ) -> Result<()> {
        let Some((signature, true)) = parameter_signature(node, params, self.source, self.cancel)
        else {
            return self.cancel.check();
        };
        (self.emit)(Fact::Binding(Binding {
            scope: context.scope,
            name: "@cpp-parameter-types".into(),
            target: Some(context.source),
            module: Some(signature),
            imported_name: None,
            type_name: None,
            kind: "cpp_parameter_types",
            span: span(node),
        }))
    }

    pub(in crate::infrastructure::parse) fn cpp_arguments(
        &mut self,
        node: Node<'_>,
        callee: Node<'_>,
        context: &Context,
    ) -> Result<()> {
        if self.projection.is_some() || !matches!(callee.kind(), "identifier" | "field_expression")
        {
            return Ok(());
        }
        let mut infer = Inference {
            source: self.source,
            cancel: self.cancel,
            remaining: 192,
        };
        let member = callee.kind() == "field_expression";
        let proof = if member {
            let Some(cv) = infer.receiver(callee) else {
                return self.cancel.check();
            };
            Some(cv)
        } else {
            None
        };
        let (signature, mode) =
            if let Some(sig) = inferred_signature(node, self.source, self.cancel)? {
                let Some(args) = node.child_by_field_name("arguments") else {
                    return Ok(());
                };
                let inferred = args.named_children(&mut args.walk()).any(|a| {
                    matches!(
                        a.kind(),
                        "identifier" | "parenthesized_expression" | "call_expression"
                    )
                });
                (sig, proof.or(inferred.then_some("inferred")))
            } else if !member && let Some((name, kind)) = infer.symbolic(node, self.cxx_header) {
                (name.to_owned(), Some(kind))
            } else {
                return self.cancel.check();
            };
        (self.emit)(Fact::Binding(Binding {
            scope: context.scope,
            name: "@cpp-literals".into(),
            target: None,
            module: Some(signature),
            imported_name: mode.map(str::to_owned),
            type_name: None,
            kind: "cpp_literal_arguments",
            span: span(callee),
        }))
    }
}
