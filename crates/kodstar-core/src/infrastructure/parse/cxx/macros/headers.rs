// Purpose: C 함수 머리를 만드는 매크로와 조건 양쪽의 공통 구조를 검증한다.
// Pattern: Structural verification.
// Usage: C 전처리기 순회가 같은 범위 안의 지시문을 원문 순서대로 전달한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/macros.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/macros/requirements.rs.

use super::{
    forward,
    wrappers::{identifier, primitive},
};
use crate::domain::{
    diagnostics::Result,
    facts::{Binding, Fact},
};
use crate::infrastructure::parse::{Context, Extractor, span, text};
use tree_sitter::Node;

// Accept only a simple pasted function header and an optional matching
// prototype. A generated helper between the two must close its own body.
pub(super) fn plain(node: Node<'_>, source: &[u8]) -> bool {
    if node.has_error() || node.byte_range().len() > 4096 {
        return false;
    }
    let Some(args) = node.child_by_field_name("parameters") else {
        return false;
    };
    let Some(body) = node.child_by_field_name("value") else {
        return false;
    };
    let Some(param) = text(args, source)
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .map(str::trim_ascii)
    else {
        return false;
    };
    let body = text(body, source);
    if !identifier(param) || !body.contains("##") {
        return false;
    }
    let joined = body.replace("\\\r\n", "").replace("\\\n", "");
    let signature = match joined.split_once(';') {
        Some((signature, rest)) => {
            let signature = signature.trim_ascii();
            let Some(prelude) = rest.trim_ascii().strip_suffix(signature) else {
                return false;
            };
            if !prelude.is_empty() && !helper(prelude.trim_ascii(), signature) {
                return false;
            }
            signature
        }
        None => joined.trim_ascii(),
    };
    let Some((head, tail)) = signature.split_once("##") else {
        return false;
    };
    let mut words = head.split_ascii_whitespace();
    if !words.next().is_some_and(primitive)
        || !words
            .next()
            .is_some_and(|prefix| identifier(prefix) && prefix != param)
        || words.next().is_some()
    {
        return false;
    }
    tail.trim_ascii()
        .strip_prefix(param)
        .is_some_and(|s| matches!(s.trim_ascii(), "(void)" | "()"))
}

fn helper(code: &str, signature: &str) -> bool {
    let Some((prefix, params)) = signature.split_once('(') else {
        return false;
    };
    let Some((declaration, body)) = code.split_once('{') else {
        return false;
    };
    let Some(body) = body.trim_ascii().strip_suffix('}') else {
        return false;
    };
    if body.contains(['{', '}']) {
        return false;
    }
    let Some((name, others)) = declaration.trim_ascii().split_once('(') else {
        return false;
    };
    params == others
        && name
            .strip_prefix(prefix)
            .and_then(|n| n.trim_ascii_start().strip_prefix("##"))
            .is_some_and(|n| identifier(n.trim_ascii()))
}

fn definition(branch: Node<'_>) -> Option<Node<'_>> {
    let condition = branch
        .child_by_field_name("condition")
        .or_else(|| branch.child_by_field_name("name"));
    let alt = branch.child_by_field_name("alternative");
    let mut found = None;
    let mut cursor = branch.walk();
    for node in branch.named_children(&mut cursor) {
        if node.is_extra() || Some(node) == condition || Some(node) == alt {
            continue;
        }
        if found.is_some() || node.kind() != "preproc_function_def" {
            return None;
        }
        found = Some(node);
    }
    found
}

// A forwarding arm is proof only when the other arm has a complete
// header. The resolver must verify the forwarder again at the use site.
fn choice<'a>(node: Node<'_>, source: &'a [u8]) -> Option<(&'a str, Option<&'a str>)> {
    if node.has_error() || node.byte_range().len() > 8192 {
        return None;
    }
    let other = node.child_by_field_name("alternative")?;
    if other.kind() != "preproc_else" {
        return None;
    }
    let left = definition(node)?;
    let right = definition(other)?;
    let name = text(left.child_by_field_name("name")?, source);
    if name != text(right.child_by_field_name("name")?, source)
        || !identifier(name)
        || name.len() > 256
    {
        return None;
    }
    let alias = match (plain(left, source), plain(right, source)) {
        (true, true) => return Some((name, None)),
        (true, false) => right,
        (false, true) => left,
        (false, false) => return None,
    };
    let (callee, Some(1)) = forward::target(alias, source)? else {
        return None;
    };
    // Keep replacement text private. The second name must already appear
    // as a declaration in this file, not just as an arbitrary body token.
    let mut previous = node;
    for _ in 0..32 {
        previous = previous.prev_named_sibling()?;
        if previous.is_extra() {
            continue;
        }
        if previous.kind() != "preproc_function_def" {
            return None;
        }
        if text(previous.child_by_field_name("name")?, source) == callee {
            return plain(previous, source).then_some((name, Some(callee)));
        }
    }
    None
}

impl Extractor<'_> {
    pub(super) fn header_choice(&mut self, node: Node<'_>, context: &Context) -> Result<()> {
        if let Some((name, alias)) = choice(node, self.source) {
            (self.emit)(Fact::Binding(Binding {
                scope: 0,
                name: format!("@native-macro:{name}"),
                target: None,
                module: alias.map(|callee| format!("@native-macro:{callee}")),
                imported_name: None,
                type_name: context.condition.as_deref().map(str::to_owned),
                kind: "native_header_choice",
                span: span(node),
            }))?;
        }
        Ok(())
    }
}
