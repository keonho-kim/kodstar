// Purpose: Lower structured function bodies into bounded control-flow graphs.
// Pattern: Tree-sitter visitor.
// Usage: Definition extraction passes one callable before the syntax tree is released.
// Related: crates/kodstar-core/src/infrastructure/parse/program/values.rs, crates/kodstar-core/src/domain/program.rs.

mod constants;
mod control;
mod dominance;
mod frontend;
mod values;
use prost::Message;

use super::{Extractor, span, text};
use crate::domain::{diagnostics::Result, facts::Fact, program::Program};
use petgraph::graph::{DiGraph, NodeIndex};
use tree_sitter::Node;

#[derive(Clone, Copy)]
enum Op<'a> {
    Skip,
    Call(Node<'a>),
    Branch(Option<(Node<'a>, NodeIndex)>),
    Assign(Node<'a>, Node<'a>),
    Return(Option<Node<'a>>),
}
struct Cfg<'a> {
    nodes: DiGraph<(u32, Op<'a>), ()>,
    exit: NodeIndex,
    base: usize,
    language: crate::Language,
    source: &'a [u8],
    partial: bool,
}

impl<'a> Cfg<'a> {
    // Only a single allocation type on every reachable normal exit is
    // a usable factory summary. A fallthrough, throw or dynamic callee
    // deliberately prevents promotion of any one arm.
    fn allocation(&self, entry: NodeIndex, source: &[u8]) -> Option<Node<'a>> {
        let mut search = petgraph::visit::Dfs::new(&self.nodes, entry);
        let mut result = None;
        while let Some(n) = search.next(&self.nodes) {
            if !self.nodes.contains_edge(n, self.exit) {
                continue;
            }
            let Op::Return(Some(expr)) = self.nodes[n].1 else {
                return None;
            };
            if expr.kind() != "new_expression" {
                return None;
            }
            let ty = expr.child_by_field_name("constructor")?;
            if ty.kind() != "identifier"
                || result.is_some_and(|prior| text(ty, source) != text(prior, source))
            {
                return None;
            }
            result = Some(ty);
        }
        result
    }
}

fn parameter<'a>(mut n: Node<'a>) -> Option<Node<'a>> {
    for _ in 0..8 {
        if matches!(
            n.kind(),
            "identifier" | "self" | "simple_identifier" | "variable_name" | "var" | "sym_lit"
        ) {
            return Some(n);
        }
        n = n
            .child_by_field_name("name")
            .or_else(|| n.child_by_field_name("pattern"))
            .or_else(|| n.child_by_field_name("declarator"))
            .or_else(|| {
                (n.named_child_count() == 1)
                    .then(|| n.named_child(0))
                    .flatten()
            })?;
    }
    None
}

impl Extractor<'_> {
    pub(super) fn program(&mut self, node: Node<'_>, context: &mut super::Context) -> Result<()> {
        let owner = context.source;
        context.function_addresses = None;
        let Some(frontend::Body {
            root: body,
            params: mut ir,
            pointers,
            tail,
        }) = frontend::callable(node, self.language, self.source)
        else {
            return Ok(());
        };
        if node.has_error()
            || node.byte_range().len() > self.fact_limit
            || body.descendant_count() > self.fact_limit / 16
        {
            ir.partial = true;
        } else {
            self.cancel.check()?;
            let mut nodes = DiGraph::new();
            let exit = nodes.add_node((0, Op::Skip));
            let mut cfg = Cfg {
                nodes,
                exit,
                base: node.start_position().row,
                language: self.language,
                source: self.source,
                partial: false,
            };

            let entry = cfg.lower(body, exit, 0, tail);
            ir.partial |= cfg.partial;
            if matches!(
                self.language,
                crate::Language::JavaScript | crate::Language::TypeScript
            ) && !cfg.partial
                && node.child_by_field_name("return_type").is_none()
                && !node.kind().contains("generator")
                && !node.children(&mut node.walk()).any(|v| v.kind() == "async")
                && let Some(ty) = cfg.allocation(entry, self.source)
            {
                let ty_name = self.bounded_text(text(ty, self.source))?;
                (self.emit)(Fact::Binding(crate::domain::facts::Binding {
                    scope: owner,
                    name: "@allocation".into(),
                    target: Some(owner),
                    module: None,
                    imported_name: None,
                    type_name: Some(ty_name),
                    kind: "allocation_type",
                    span: span(ty),
                }))?;
            }

            if cfg.nodes.node_count() > 2
                && cfg
                    .nodes
                    .node_indices()
                    .any(|i| matches!(cfg.nodes[i].1, Op::Branch(_)))
            {
                cfg.control(entry, &mut ir);
            }
            if !ir.params.is_empty() || body.named_child_count() > 0 {
                let shared_objects = matches!(
                    self.language,
                    crate::Language::Python
                        | crate::Language::JavaScript
                        | crate::Language::TypeScript
                        | crate::Language::Java
                        | crate::Language::Ruby
                        | crate::Language::CSharp
                );
                cfg.values(
                    entry,
                    node.start_byte(),
                    context,
                    (shared_objects, pointers),
                    &mut ir,
                    self.cancel,
                )?;
            }
        }
        if matches!(self.language, crate::Language::C | crate::Language::Cpp)
            && !ir.arguments.is_empty()
        {
            // Only actual operands demanded by the data-flow graph can
            // introduce a callback edge. Exclude ordinary scalar formals.
            let mut emitted = std::collections::BTreeSet::new();
            for args in &ir.arguments {
                for pair in args.references.as_chunks::<2>().0 {
                    let offset = node.start_byte() + pair[1] as usize;
                    if emitted.insert(offset)
                        && let Some(id) = node.descendant_for_byte_range(offset, offset + 1)
                        && id.kind() == "identifier"
                        && id.start_byte() == offset
                        && !ir.params.iter().any(|name| name == text(id, self.source))
                    {
                        let expression = format!("@address:{}", self.reference_text(id)?);
                        (self.emit)(Fact::Use(crate::domain::facts::SyntaxUse {
                            source: owner,
                            scope: owner,
                            expression,
                            relation: crate::domain::relations::RelationKind::References,
                            span: span(id),
                            condition: None,
                            type_only: false,
                        }))?;
                    }
                }
            }
        }
        let data = if ir.encoded_len() > self.fact_limit.saturating_sub(256).min(32768) {
            Program {
                partial: true,
                ..Default::default()
            }
            .encode_to_vec()
        } else {
            ir.encode_to_vec()
        };
        (self.emit)(Fact::Program {
            owner,
            span: span(node),
            body: data,
        })
    }
}
