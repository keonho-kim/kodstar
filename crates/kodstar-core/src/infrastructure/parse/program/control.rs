// Purpose: Build a single structured control-flow graph across the source grammars.
// Pattern: Continuation passing.
// Usage: Program lowering builds successors before tabulating entry facts.
// Related: crates/kodstar-core/src/infrastructure/parse/program.rs, crates/kodstar-core/src/infrastructure/parse/program/dominance.rs.

use super::{Cfg, Node, NodeIndex, Op, text};
use crate::Language;
use crate::infrastructure::parse::child_kind;

impl<'a> Cfg<'a> {
    // The same continuation is shared by both alternatives. A return or
    // exception always leaves through the synthetic exit.
    pub(super) fn lower(
        &mut self,
        n: Node<'a>,
        next: NodeIndex,
        depth: u32,
        tail: bool,
    ) -> NodeIndex {
        if depth > 64 || self.nodes.node_count() >= 4096 {
            self.partial = true;
            return next;
        }
        let line = (n.start_position().row - self.base) as u32;
        let get = |field: &str| n.child_by_field_name(field);
        let child = |i| n.named_child(i);
        let first = child(0);
        let last = n
            .named_child_count()
            .checked_sub(1)
            .and_then(|i| child(i as u32));
        let word = first.map_or("", |x| text(x, self.source));
        let kind = n.kind();
        let mut dest = next;
        let op = match kind {
            "variable_declaration" if self.language == Language::Zig => {
                if let (Some(l), Some(r)) = (first, last)
                    && l != r
                {
                    Op::Assign(l, r)
                } else {
                    return next;
                }
            }
            "property_declaration" => {
                let left = get("name")
                    .and_then(|p| p.child_by_field_name("bound_identifier").or(Some(p)))
                    .or_else(|| {
                        child_kind(n, &["variable_declaration"]).and_then(|d| d.named_child(0))
                    });
                if let (Some(l), Some(r)) = (left, get("value").or(last))
                    && l != r
                {
                    Op::Assign(l, r)
                } else {
                    return next;
                }
            }
            "list_lit" if word.eq_ignore_ascii_case("let") || word.eq_ignore_ascii_case("let*") => {
                let mut end = next;
                for i in (2..n.named_child_count()).rev() {
                    if let Some(body) = child(i as u32) {
                        end = self.lower(body, end, depth + 1, tail && Some(body) == last);
                    }
                }
                if let Some(locals) = child(1) {
                    for i in (0..locals.named_child_count()).rev() {
                        if let Some(pair) = locals.named_child(i as u32)
                            && let (Some(left), Some(right)) =
                                (pair.named_child(0), pair.named_child(1))
                        {
                            let v = self.nodes.add_node((line, Op::Assign(left, right)));
                            self.nodes.add_edge(v, end, ());
                            end = v;
                        }
                    }
                }
                return end;
            }
            "case_expr" | "match_expression" | "switch_statement" | "switch_expression"
            | "when_expression" | "select_statement" => {
                let branch = self.nodes.add_node((line, Op::Branch(None)));
                let clauses = get("body").unwrap_or(n);
                let mut matched = false;
                for clause in clauses.named_children(&mut clauses.walk()) {
                    if !matches!(
                        clause.kind(),
                        "cr_clause"
                            | "match_arm"
                            | "when_entry"
                            | "case_statement"
                            | "switch_case"
                            | "switch_default"
                            | "switch_section"
                            | "switch_block_statement_group"
                            | "switch_rule"
                            | "expression_case"
                            | "default_case"
                    ) {
                        continue;
                    }
                    let arm = clause
                        .child_by_field_name("body")
                        .or_else(|| clause.child_by_field_name("value"))
                        .unwrap_or(clause);
                    let arm = self.lower(arm, next, depth + 1, tail);
                    self.nodes.update_edge(branch, arm, ());
                    matched = true;
                }
                if !matched || matches!(kind, "switch_statement" | "select_statement") {
                    self.nodes.update_edge(branch, next, ());
                    self.partial = true;
                }
                return branch;
            }
            "block"
            | "statement_block"
            | "compound_statement"
            | "statement_list"
            | "statements"
            | "body_statement"
            | "declaration_list"
            | "lexical_declaration"
            | "variable_declaration"
            | "else_clause"
            | "function_body"
            | "do_block"
            | "clause_body"
            | "defun"
            | "then"
            | "else"
            | "switch_case"
            | "case_statement"
            | "switch_default"
            | "switch_section"
            | "switch_block_statement_group"
            | "switch_rule"
            | "expression_case"
            | "default_case"
            | "when_entry" => {
                let mut end = next;
                let mut implicit = tail;
                for i in (0..n.named_child_count()).rev() {
                    let Some(stmt) = child(i as u32) else {
                        continue;
                    };
                    if stmt.is_extra() || stmt.kind() == "defun_header" {
                        continue;
                    }
                    end = self.lower(stmt, end, depth + 1, implicit);
                    implicit = false;
                }
                return end;
            }
            "list_lit" | "call" if word.eq_ignore_ascii_case("if") => {
                let (cond, a, b) = if kind == "list_lit" {
                    (child(1), child(2), child(3))
                } else if let Some(args) = child_kind(n, &["arguments"]) {
                    let keywords = child_kind(args, &["keywords"]);
                    let item = |i| keywords?.named_child(i)?.child_by_field_name("value");
                    (
                        args.named_child(0),
                        item(0).or_else(|| child_kind(n, &["do_block"])),
                        item(1),
                    )
                } else {
                    (None, None, None)
                };
                return self.fork((cond, a, b), next, line, depth, tail);
            }
            "if_statement"
            | "if_expression"
            | "if"
            | "elif"
            | "elif_clause"
            | "ternary_expression"
            | "conditional_expression"
            | "conditional_operator"
            | "conditional" => {
                if kind == "conditional_expression" && self.language == crate::Language::Python {
                    return self.fork((child(1), first, child(2)), next, line, depth, tail);
                }
                let cond = get("condition").or(first);
                let a = get("consequence")
                    .or_else(|| get("body"))
                    .or_else(|| child(1));
                let b = get("alternative").or_else(|| child(2));
                return self.fork((cond, a, b), next, line, depth, tail);
            }
            "for_statement"
            | "while_statement"
            | "while_expression"
            | "for_expression"
            | "enhanced_for_statement"
            | "while"
            | "for" => {
                let p = self.nodes.add_node((line, Op::Branch(None)));
                let body = get("body").map_or(p, |a| self.lower(a, p, depth + 1, false));
                self.nodes[p].1 = Op::Branch(get("condition").map(|c| (c, body)));
                self.nodes.update_edge(p, body, ());
                self.nodes.update_edge(p, next, ());
                if !kind.starts_with("while") {
                    self.partial = true
                }
                return p;
            }
            "throw_statement" | "raise_statement" => {
                dest = self.exit;
                Op::Skip
            }
            "return_statement" | "return_expression" | "return" | "control_transfer_statement" => {
                let value = get("result").or(first);
                if let Some(expr) = value
                    && matches!(
                        expr.kind(),
                        "if_expression"
                            | "conditional_expression"
                            | "ternary_expression"
                            | "conditional_operator"
                            | "match_expression"
                            | "when_expression"
                    )
                {
                    return self.lower(expr, self.exit, depth + 1, true);
                }
                dest = self.exit;
                Op::Return(value)
            }
            "local_variable_declaration" | "declaration" => {
                let mut end = next;
                for i in (0..n.named_child_count()).rev() {
                    if let Some(c) = child(i as u32).filter(|c| {
                        matches!(
                            c.kind(),
                            "variable_declarator" | "init_declarator" | "variable_declaration"
                        )
                    }) {
                        end = self.lower(c, end, depth + 1, false);
                    }
                }
                return end;
            }
            "expression_statement" | "arrow_expression_clause" => {
                if let Some(expr) = first {
                    return self.lower(
                        expr,
                        next,
                        depth + 1,
                        kind == "arrow_expression_clause"
                            || (tail && n.end_byte() == expr.end_byte()),
                    );
                }
                return next;
            }
            "binary_operator"
                if self.language == Language::Elixir
                    && get("operator").is_some_and(|o| text(o, self.source) == "=") =>
            {
                if let (Some(l), Some(r)) = (get("left"), get("right")) {
                    Op::Assign(l, r)
                } else {
                    return next;
                }
            }
            "assignment"
            | "assignment_expression"
            | "assignment_statement"
            | "variable_declarator"
            | "init_declarator"
            | "short_var_declaration"
            | "let_declaration"
            | "var_spec"
            | "val_definition"
            | "var_definition"
            | "match_expr" => {
                let left = get("left")
                    .or_else(|| get("name"))
                    .or_else(|| get("pattern"))
                    .or_else(|| get("declarator"))
                    .or_else(|| get("lhs"));
                if let (Some(left), Some(right)) = (
                    left,
                    get("right").or_else(|| get("value")).or_else(|| get("rhs")),
                ) {
                    Op::Assign(left, right)
                } else {
                    return next;
                }
            }
            "comment"
            | "line_comment"
            | "block_comment"
            | "function_definition"
            | "function_declaration"
            | "function_item" => return next,
            "break_statement" | "continue_statement" | "try_statement" | "with_statement"
            | "goto_statement" | "do_statement" => {
                self.partial = true;
                Op::Skip
            }
            _ if tail => {
                dest = self.exit;
                Op::Return(Some(n))
            }
            "call"
            | "call_expression"
            | "method_invocation"
            | "invocation_expression"
            | "function_call_expression"
            | "member_call_expression"
            | "scoped_call_expression"
            | "list_lit" => Op::Call(n),
            _ => Op::Skip,
        };
        let here = self.nodes.add_node((line, op));
        self.nodes.add_edge(here, dest, ());
        here
    }

    fn fork(
        &mut self,
        (guard, left, right): (Option<Node<'a>>, Option<Node<'a>>, Option<Node<'a>>),
        next: NodeIndex,
        line: u32,
        depth: u32,
        tail: bool,
    ) -> NodeIndex {
        self.partial |= left.is_none();
        let yes = left.map_or(next, |n| self.lower(n, next, depth + 1, tail));
        let no = right.map_or(next, |n| self.lower(n, next, depth + 1, tail));
        let p = self
            .nodes
            .add_node((line, Op::Branch(guard.map(|n| (n, yes)))));
        self.nodes.update_edge(p, yes, ());
        self.nodes.update_edge(p, no, ());
        p
    }
}
