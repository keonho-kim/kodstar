// Purpose: C/C++ 열거자 매크로와 X 매크로 목록의 검증된 이름을 호출 위치에 복원한다.
// Pattern: Bounded source-order table.
// Usage: 전처리 지시문과 macro_enumerator 노드를 방문하는 동안 한 파일에서만 빌린다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/macros.rs, crates/kodstar-core/src/infrastructure/parse/members.rs.

use super::macros::wrappers::identifier;
use crate::domain::{diagnostics::Result, relations::RelationKind};
use crate::infrastructure::parse::{Context, Extractor, cxx::tokens::token_end, span, text};
use smallvec::SmallVec;
use std::{collections::BTreeMap, sync::Arc};
use tree_sitter::Node;

#[derive(Default)]
pub(in crate::infrastructure::parse) struct Rules<'a> {
    visible: BTreeMap<&'a str, Rule<'a>>,
}

struct Rule<'a> {
    parameters: &'a str,
    body: &'a str,
    guard: Option<Arc<str>>,
}

struct Cases<'a> {
    names: SmallVec<[String; 1]>,
    callback: Option<&'a str>,
}

impl<'a> Rules<'a> {
    pub(super) fn clear(&mut self) {
        self.visible.clear();
    }

    pub(super) fn remove(&mut self, name: &str) {
        self.visible.remove(name);
    }

    pub(super) fn define(
        &mut self,
        name: &'a str,
        node: Node<'_>,
        source: &'a [u8],
        context: &Context,
        budget: usize,
    ) {
        // A redefinition, even an unrecognized one, ends the previous proof.
        self.remove(name);
        if name.len() > 256
            || node.has_error()
            || node.byte_range().len() > 65536
            || (self.visible.len() + 1) * 192 > budget / 8
        {
            return;
        }
        let Some(params) = node.child_by_field_name("parameters") else {
            return;
        };
        let Some(value) = node.child_by_field_name("value") else {
            return;
        };
        let body = skip(text(value, source));
        if !body
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        {
            return;
        }
        self.visible.insert(
            name,
            Rule {
                parameters: text(params, source),
                body,
                guard: context.condition.clone(),
            },
        );
    }

    fn lookup(&self, name: &str, context: &Context) -> Option<&Rule<'a>> {
        let rule = self.visible.get(name)?;
        (rule.guard.is_none() || rule.guard == context.condition).then_some(rule)
    }

    fn cases(
        &self,
        name: &str,
        args: &'a str,
        context: &Context,
        budget: usize,
    ) -> Option<Cases<'a>> {
        let rule = self.lookup(name, context)?;
        if args.len() > 4096 {
            return None;
        }
        let (values, rest) = arguments(args)?;
        if !rest.is_empty() {
            return None;
        }
        let mut cases = Cases {
            names: SmallVec::new(),
            callback: None,
        };
        if let Some(item) = rule.enumerator(&values) {
            cases.names.push(item);
            return Some(cases);
        }
        // X lists may contain quoted commas and escaped line endings.
        // Require every entry to match before publishing even the first one.
        let [callback] = values.as_slice() else {
            return None;
        };
        let callback_rule = self.lookup(callback, context)?;
        let param = rule
            .parameters
            .strip_prefix('(')?
            .strip_suffix(')')?
            .trim_ascii();
        if !identifier(param)
            || callback == &name
            || !callback_rule.body.trim_ascii().ends_with(',')
        {
            return None;
        }
        let mut body = rule.body;
        while !body.is_empty() {
            if (cases.names.len() + 1) * 320 > budget / 8 {
                return None;
            }
            let (args, tail) = arguments(skip(body.strip_prefix(param)?))?;
            cases.names.push(callback_rule.enumerator(&args)?);
            body = skip(tail);
        }
        cases.callback = Some(callback);
        Some(cases)
    }
}

impl Rule<'_> {
    fn enumerator(&self, values: &[&str]) -> Option<String> {
        if self.body.len() > 4096 {
            return None;
        }
        let mut formals = self
            .parameters
            .strip_prefix('(')?
            .strip_suffix(')')?
            .split(',')
            .map(str::trim_ascii);
        let params: SmallVec<[&str; 4]> = formals.by_ref().take(32).collect();
        if formals.next().is_some()
            || values.len() != params.len()
            || params
                .iter()
                .enumerate()
                .any(|(i, n)| !identifier(n) || params[..i].contains(n))
        {
            return None;
        }
        let mut tail = self.body;
        let mut result = String::new();
        let mut substituted = false;
        loop {
            let (part, rest) = word(tail)?;
            let piece = if let Some(i) = params.iter().position(|p| *p == part) {
                substituted = true;
                values[i]
            } else {
                part
            };
            if result.len() + piece.len() > 256
                || !piece
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return None;
            }
            result.push_str(piece);
            tail = skip(rest);
            let Some(next) = tail.strip_prefix("##") else {
                break;
            };
            tail = skip(next);
        }
        if !substituted || !identifier(&result) {
            return None;
        }
        // Accept a single attribute invocation before the initializer.
        if let Some((attr, rest)) = word(tail) {
            if !identifier(attr) || params.contains(&attr) {
                return None;
            }
            let (_, rest) = arguments(skip(rest))?;
            tail = skip(rest);
        }
        let tail = tail.trim_ascii();
        if !matches!(tail, "" | ",") {
            let expr = tail.strip_prefix('=')?.trim_ascii().trim_end_matches(',');
            if expr.is_empty() || expr.contains([',', ';', '{', '}']) || expr.starts_with('=') {
                return None;
            }
        }
        Some(result)
    }
}

fn skip(mut value: &str) -> &str {
    loop {
        value = value.trim_ascii_start();
        let Some(rest) = value
            .strip_prefix("\\\n")
            .or_else(|| value.strip_prefix("\\\r\n"))
        else {
            return value;
        };
        value = rest;
    }
}

fn word(value: &str) -> Option<(&str, &str)> {
    let n = value
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    (n > 0).then(|| value.split_at(n))
}

type Arguments<'a> = SmallVec<[&'a str; 4]>;

fn arguments(value: &str) -> Option<(Arguments<'_>, &str)> {
    let value = value.strip_prefix('(')?;
    let bytes = value.as_bytes();
    let mut result = Arguments::new();
    let (mut start, mut i, mut depth) = (0, 0, 0usize);
    while i < bytes.len() {
        if let Some(end) = token_end(bytes, i) {
            i = end;
            continue;
        }
        match bytes[i] {
            b'(' => depth += 1,
            b',' | b')' if depth == 0 => {
                let arg = value[start..i].trim_ascii();
                if arg.is_empty() || result.len() >= 32 {
                    return None;
                }
                result.push(arg);
                if bytes[i] == b')' {
                    return Some((result, &value[i + 1..]));
                }
                start = i + 1;
            }
            b')' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    None
}

impl Extractor<'_> {
    pub(super) fn generated_cases(
        &mut self,
        node: Node<'_>,
        name: &str,
        context: &Context,
    ) -> Result<bool> {
        if !node.has_error()
            && let Some(args) = node.child_by_field_name("arguments")
            && let Some(cases) =
                self.enum_rules
                    .cases(name, text(args, self.source), context, self.fact_limit)
        {
            if let Some(callback) = cases.callback {
                let mut site = span(args);
                let before = &text(args, self.source)[1..];
                let n = before.len() - before.trim_ascii_start().len() + 1;
                let prefix = &self.source[args.start_byte()..args.start_byte() + n];
                site.start_byte += n;
                site.end_byte = site.start_byte + callback.len();
                site.column = memchr::memrchr(b'\n', prefix).map_or(site.column + n, |at| n - at);
                site.line += memchr::memchr_iter(b'\n', prefix).count();
                site.end_line = site.line;
                site.end_column = site.column + callback.len();
                self.usage(
                    context,
                    format!("@native-macro:{callback}"),
                    RelationKind::References,
                    site,
                )?;
            }
            for value in cases.names {
                self.cancel.check()?;
                self.enum_case(&value, node, context)?;
            }
            return Ok(true);
        }
        Ok(false)
    }
}
