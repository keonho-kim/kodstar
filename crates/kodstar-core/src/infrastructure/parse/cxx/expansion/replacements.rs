// Purpose: 원문 순서와 토큰 경계를 보존할 수 있는 지역 선언 및 복수 호출 치환만 허용한다.
// Pattern: Conservative Recognition.
// Usage: C/C++ 소스 투영이 지시문과 호출을 파일 순서대로 전달한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/expansion.rs, crates/kodstar-core/src/infrastructure/parse/cxx/macros/wrappers.rs.

use super::super::macros::wrappers::identifier;
use std::collections::BTreeMap;
use tree_sitter::Tree;

#[derive(Default)]
pub(super) struct Rules<'a> {
    definitions: BTreeMap<&'a str, Rule<'a>>,
}
struct Rule<'a> {
    formal: Option<&'a str>,
    body: &'a str,
    declared: bool,
}
fn word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

impl<'a> Rules<'a> {
    pub(super) fn empty(&self) -> bool {
        self.definitions.is_empty()
    }
    pub(super) fn known(&self, key: &str) -> bool {
        self.definitions.contains_key(key)
    }
    pub(super) fn directive(
        &mut self,
        tree: &Tree,
        source: &'a [u8],
        start: usize,
        end: usize,
        budget: usize,
    ) -> bool {
        let Ok(line) = std::str::from_utf8(&source[start + 1..end]) else {
            return false;
        };
        let line = line.trim_ascii();
        let (kind, tail) = line.split_at(line.find(|c| !word(c)).unwrap_or(line.len()));
        if matches!(kind, "include" | "include_next" | "import" | "pragma") {
            self.definitions.clear();
            return true;
        }
        if !matches!(kind, "define" | "undef") {
            return true;
        }
        let tail = tail.trim_ascii_start();
        let (name, rest) = tail.split_at(tail.find(|c| !word(c)).unwrap_or(tail.len()));
        self.definitions.remove(name);
        if kind == "undef"
            || name.len() > 256
            || !identifier(name)
            || rest.len() > 4096
            || rest.contains(['#', '\\', '\'', '"', '/', '\n'])
        {
            return true;
        }
        // Never apply a definition from a conditional branch to its sibling.
        let Some(node) = tree
            .root_node()
            .named_descendant_for_byte_range(start, start + 1)
        else {
            return true;
        };
        if !matches!(node.kind(), "preproc_def" | "preproc_function_def")
            || node.has_error()
            || node.parent() != Some(tree.root_node())
        {
            return true;
        }
        let (formal, body) = if let Some(rest) = rest.strip_prefix('(') {
            let Some((arg, body)) = rest.split_once(')') else {
                return true;
            };
            let arg = arg.trim_ascii();
            if !identifier(arg) {
                return true;
            }
            (Some(arg), body.trim_ascii())
        } else {
            let alias = rest.trim_ascii();
            if !identifier(alias) || name == alias {
                return true;
            }
            (None, alias)
        };
        if body.is_empty() || !body.is_ascii() {
            return true;
        }
        if (self.definitions.len() + 1) * 192 > budget {
            return false;
        }
        self.definitions.insert(
            name,
            Rule {
                formal,
                body,
                declared: false,
            },
        );
        true
    }

    // Return true for replacing the entire invocation, false for a name only.
    pub(super) fn replace(
        &mut self,
        tree: &Tree,
        source: &[u8],
        start: usize,
        name: &str,
        args: &str,
    ) -> Option<(bool, String)> {
        let rule = self.definitions.get(name)?;
        let body = rule.body;
        let Some(param) = rule.formal else {
            let node = tree
                .root_node()
                .named_descendant_for_byte_range(start, start + name.len())?;
            let kind = node.parent()?.kind();
            let declaration = kind == "function_declarator" && node.kind() == "identifier";
            if self.known(body) || !(declaration || (kind == "call_expression" && rule.declared)) {
                return None;
            }
            if declaration {
                self.definitions.get_mut(name)?.declared = true;
            }
            return Some((false, body.to_owned()));
        };
        let actual = args.strip_prefix('(')?.strip_suffix(')')?.trim_ascii();
        if param == body
            && actual.starts_with('(')
            && actual.ends_with(')')
            && !actual.contains(['#', '\\', '/', '"', '\''])
        {
            // Prototype wrappers already expose the real parameter list.
            // Parenthesized identity expressions can still expose nested calls.
            let token = tree
                .root_node()
                .named_descendant_for_byte_range(start, start + name.len())?;
            return (token.kind() != "macro_signature").then(|| (true, actual.to_owned()));
        }
        if !simple(actual) {
            return None;
        }
        let mut replacement = substitute(body, param, actual)?;
        if let Some((head, tail)) = replacement.split_once('{') {
            let (signature, _) = head.split_once('(')?;
            let mut words = signature.split_ascii_whitespace().rev();
            if words.next()? != actual
                || !identifier(actual)
                || !matches!(
                    words.next()?,
                    "void" | "int" | "char" | "double" | "float" | "bool"
                )
                || !words.all(|w| matches!(w, "inline" | "static" | "extern"))
                || !tail.ends_with('}')
                || tail[..tail.len() - 1].contains(['{', '}'])
            {
                return None;
            }
            // Only descend into a direct return of a known, non-recursive expression.
            if let Some(expr) = tail
                .trim_ascii()
                .strip_prefix("return ")
                .and_then(|s| s.strip_suffix('}'))
                .map(str::trim_ascii)
                .and_then(|s| s.strip_suffix(';'))
                && let Some((inner, arg)) = expr.split_once('(')
                && let Some(nested) = self.definitions.get(inner.trim_ascii())
            {
                let arg = arg.strip_suffix(')')?.trim_ascii();
                if !simple(arg) {
                    return None;
                }
                let expr = substitute(nested.body, nested.formal?, arg)?;
                if !multiple_calls(&expr) {
                    return None;
                }
                replacement = format!("{head}{{return {expr};}}");
            }
        } else if !multiple_calls(&replacement) {
            return None;
        }
        if source
            .get(start.wrapping_sub(1))
            .is_some_and(|b| *b >= 0x80)
        {
            return None;
        }
        Some((true, replacement))
    }
}

fn simple(s: &str) -> bool {
    s.len() <= 256 && (identifier(s) || super::super::arguments::numeric(s).is_some())
}

fn substitute(body: &str, key: &str, value: &str) -> Option<String> {
    let mut output = String::new();
    let mut rest = body;
    while !rest.is_empty() {
        let n = rest.find(|c| !word(c)).unwrap_or(rest.len());
        let token = &rest[..n];
        output.push_str(if token == key { value } else { token });
        rest = &rest[n..];
        if !rest.is_empty() {
            output.push(rest.as_bytes()[0] as char);
            rest = &rest[1..];
        }
        if output.len() > 4096 {
            return None;
        }
    }
    Some(output)
}

// Plain forwarding and argument reordering have separate, candidate-only
// rules. Only independent, simple calls can be split into several targets.
fn multiple_calls(value: &str) -> bool {
    let value = value.trim_ascii();
    let Some(value) = value.strip_prefix('(').and_then(|v| v.strip_suffix(')')) else {
        return false;
    };
    let mut count = 0;
    for part in value.split(['+', ',']) {
        let Some((target, arg)) = part.trim_ascii().split_once('(') else {
            return false;
        };
        let Some(arg) = arg.strip_suffix(')') else {
            return false;
        };
        if !identifier(target.trim_ascii())
            || !(arg.trim_ascii().is_empty() || simple(arg.trim_ascii()))
        {
            return false;
        }
        count += 1;
    }
    count > 1 && count <= 32
}
