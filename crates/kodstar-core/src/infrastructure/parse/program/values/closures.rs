// Purpose: Bind a live local function to its arguments and lexical captures.
// Pattern: On-demand closure application.
// Usage: The CFG worklist keeps source ranges only while the owning syntax tree is live.
// Related: crates/kodstar-core/src/infrastructure/parse/program/values/arguments.rs, crates/kodstar-core/src/infrastructure/parse/program/values/heap.rs.

use super::super::frontend;
use super::{Evaluation, Node, State, Values, text};
use crate::domain::program::LocalFunction;

impl State {
    pub(super) fn closure<'a>(&self, mut node: Node<'a>, source: &[u8]) -> Option<Node<'a>> {
        if node.kind() == "identifier" {
            if self.closures.is_empty() {
                return None;
            }
            let range = self.closures.get(text(node, source))?;
            while node.start_byte() > range.start || node.end_byte() < range.end {
                node = node.parent()?;
            }
            node = node.named_descendant_for_byte_range(range.start, range.end)?;
        }
        (matches!(
            node.kind(),
            "lambda" | "arrow_function" | "closure_expression" | "function_expression"
        ))
        .then_some(node)
    }
}

fn expression(mut body: Node<'_>) -> Option<Node<'_>> {
    if matches!(body.kind(), "statement_block" | "block") {
        if body.named_child_count() != 1 {
            return None;
        }
        body = body.named_child(0)?;
        if body.kind() == "return_statement" {
            body = body.named_child(0)?;
        }
    }
    Some(body)
}

impl Evaluation<'_> {
    pub(super) fn invoke(
        &mut self,
        closure: Node<'_>,
        args: &[Node<'_>],
        s: &State,
        depth: u8,
    ) -> Values {
        let Some(body) = frontend::callable(closure, self.language, self.source) else {
            self.partial = true;
            return Values::new();
        };
        let cost = s.cost();
        if self.bytes <= cost
            || body.params.partial
            || body.params.params.len() != args.len()
            || depth > 32
        {
            self.partial = true;
            return Values::new();
        }
        self.bytes -= cost;
        let mut local = s.clone();
        for (formal, &arg) in body.params.params.iter().zip(args) {
            let value = self.read(arg, s, depth);
            local.values.insert(formal.clone(), value);
            local.closures.remove(formal);
            local.pointers.remove(formal);
            let locations = self.roots(arg, s);
            if !locations.is_empty() {
                local
                    .pointers
                    .insert(formal.clone(), locations.into_iter().collect());
            }
            local
                .constants
                .assign(formal, s.constants.evaluate(arg, self.source, 0));
        }
        let Some(expr) = expression(body.root) else {
            self.partial = true;
            return Values::new();
        };
        self.read(expr, &local, depth)
    }

    // An inline function without captures can be bound immediately. Complex
    // closures must not acquire the input slots of a same-named global function.
    pub(super) fn callback(&mut self, closure: Node<'_>, position: u32) -> Option<LocalFunction> {
        let body = frontend::callable(closure, self.language, self.source)?;
        if body.params.partial {
            return None;
        }
        let mut nodes = vec![expression(body.root)?];
        let mut inputs = Vec::new();
        while let Some(node) = nodes.pop() {
            if self.fuel == 0 || nodes.len() > 1024 {
                return None;
            }
            self.fuel -= 1;
            match node.kind() {
                "identifier" | "simple_identifier" => {
                    let slot = body
                        .params
                        .params
                        .iter()
                        .position(|p| p == text(node, self.source))?;
                    inputs.push(slot as u32);
                }
                "number" | "integer" | "string" | "string_literal" | "true" | "false" => {}
                "binary_expression"
                | "binary_operator"
                | "parenthesized_expression"
                | "unary_expression" => {
                    nodes.extend(node.named_children(&mut node.walk()));
                }
                _ => return None,
            }
        }
        inputs.sort_unstable();
        inputs.dedup();
        Some(LocalFunction { position, inputs })
    }
}
