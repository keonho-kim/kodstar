// Purpose: Turn a branch over a live formal into a reusable edge condition.
// Pattern: Predicate abstraction.
// Usage: The sparse CFG worklist keeps both successors when no witness exists.
// Related: crates/kodstar-core/src/infrastructure/parse/program/constants.rs, crates/kodstar-core/src/domain/program/predicate.rs.

use super::super::constants::Constant;
use super::{Node, State, text};
use crate::domain::program::predicate::{EQUAL, GREATER, Guard, LESS};

impl State {
    pub(super) fn formal(&self, name: &str) -> Option<u32> {
        let bindings = self.values.get(name)?;
        let t = bindings.first()?;
        (bindings.len() == 1
            && t.field.is_empty()
            && t.through.is_empty()
            && t.needs.is_empty()
            && !self.transformed.contains(name))
        .then_some(t.input)
    }
    pub(super) fn producer(&self, n: Node<'_>, source: &[u8], base: usize) -> Option<u32> {
        if matches!(
            n.kind(),
            "call"
                | "call_expression"
                | "method_invocation"
                | "invocation_expression"
                | "function_call_expression"
        ) {
            let callee = n
                .child_by_field_name("function")
                .or_else(|| n.child_by_field_name("name"))
                .or_else(|| n.named_child(0))?;
            Some((super::super::super::call_expressions::site(callee).start_byte() - base) as u32)
        } else {
            self.producers.get(text(n, source)).copied()
        }
    }
    pub(super) fn predicate(
        &self,
        mut node: Node<'_>,
        source: &[u8],
        base: usize,
    ) -> Option<Guard> {
        let subject = |n| {
            self.formal(text(n, source))
                .map(|i| (i, None))
                .or_else(|| self.producer(n, source, base).map(|p| (0, Some(p))))
        };
        let mut negate = false;
        loop {
            match node.kind() {
                "parenthesized_expression" | "parenthesized" | "condition_clause" | "condition" => {
                    node = node.named_child(0)?
                }
                "not_operator" | "unary_expression" => {
                    let arg = node.named_child(0)?;
                    if !matches!(
                        source[node.start_byte()..arg.start_byte()].trim_ascii(),
                        b"!" | b"not"
                    ) {
                        return None;
                    }
                    node = arg;
                    negate = !negate;
                }
                _ => break,
            }
        }
        let mut guard = if let Some((index, producer)) = subject(node) {
            let mut g = Constant::Bool(true).guard(index);
            g.producer = producer;
            g
        } else {
            let l = node
                .child_by_field_name("left")
                .or_else(|| node.named_child(0))?;
            let r = node
                .child_by_field_name("right")
                .or_else(|| node.named_child(1))?;
            if node.named_child_count() > 2 && node.kind() == "comparison_operator" {
                return None;
            }
            let op = source.get(l.end_byte()..r.start_byte())?.trim_ascii();
            let ((index, producer), value, rev) = if let Some(index) = subject(l) {
                (index, self.constants.evaluate(r, source, 0)?, false)
            } else {
                (subject(r)?, self.constants.evaluate(l, source, 0)?, true)
            };
            let mut guard = value.guard(index);
            guard.producer = producer;
            let (lt, gt) = if rev {
                (GREATER, LESS)
            } else {
                (LESS, GREATER)
            };
            guard.mask = match op {
                b"==" | b"===" => EQUAL,
                b"!=" | b"!==" => LESS | GREATER,
                _ if !matches!(value, Constant::Int(_)) => return None,
                b"<" => lt,
                b">" => gt,
                b"<=" => lt | EQUAL,
                b">=" => gt | EQUAL,
                _ => return None,
            };
            guard
        };
        if negate {
            guard.mask ^= 7;
        }
        Some(guard)
    }
}
