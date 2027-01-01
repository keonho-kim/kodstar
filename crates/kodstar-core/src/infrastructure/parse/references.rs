// Purpose: 호출·타입·상속의 사용 위치 사실 추출.
// Pattern: Simple Module.
// Usage: 선언 처리 후 추출 순회가 호출.
// Related: crates/kodstar-core/src/infrastructure/parse/declarations.rs, crates/kodstar-core/src/infrastructure/parse/imports.rs.

use crate::domain::diagnostics::Result;
use crate::domain::facts::{Fact, SyntaxUse};
use crate::domain::languages::Language;
use crate::domain::relations::RelationKind;
use crate::domain::source::SourceSpan;
use crate::infrastructure::parse::{Context, Extractor, imports, span, text};
use tree_sitter::Node;

impl Extractor<'_> {
    pub(super) fn callee<'a>(&self, node: Node<'a>) -> Option<Node<'a>> {
        node.child_by_field_name(self.config.call_field)
            .or_else(|| node.child_by_field_name("constructor"))
            .or_else(|| node.child_by_field_name("entity"))
            .or_else(|| node.child_by_field_name("type"))
            .or_else(|| node.named_child(0))
    }
    pub(super) fn references(
        &mut self,
        node: Node<'_>,
        node_kind: &str,
        context: &Context,
        parent: Option<Node<'_>>,
    ) -> Result<()> {
        if self.framework.enabled && node.is_named() && !node.is_extra() {
            self.framework_syntax(node, node_kind, context)?;
        }
        self.documentation_references(node, node_kind, context)?;
        let module_call = matches!(self.language, Language::JavaScript | Language::TypeScript)
            && crate::infrastructure::parse::javascript::imports::dynamic_import(node);
        if self.config.imports.contains(&node_kind) || module_call {
            imports::extract(self, node, context)?;
        }
        let declaration_head = self.language == Language::Elixir
            && (crate::infrastructure::parse::elixir::declaration_head(node, self.source)
                || crate::infrastructure::parse::elixir::capture_target(node, self.source)
                || node.child_by_field_name("target").is_some_and(|n| {
                    matches!(
                        text(n, self.source),
                        "alias" | "import" | "use" | "require" | "defstruct" | "defexception"
                    )
                }));
        let ruby_form = self.language == Language::Ruby && self.ruby_facts(node, context)?;
        if self.config.calls.contains(&node_kind)
            && !matches!(self.language, Language::CommonLisp)
            && !declaration_head
            && !module_call
            && !ruby_form
            && !(self.language == Language::Elixir && self.special_definition(node)?.is_some())
        {
            let callee = self.callee(node);
            if let Some(callee) = callee {
                self.contract_call(node, callee, context)?;
                let mut expression =
                    if let Some(target) = self.indirect_target(node, callee, context)? {
                        target
                    } else {
                        self.call_text(node, callee)?
                    };
                if self.language == Language::Rust && node_kind == "macro_invocation" {
                    expression.push('!');
                }
                if self.language == Language::Elixir {
                    let mut arity = crate::infrastructure::parse::child_kind(node, &["arguments"])
                        .map_or(0, |n| n.named_child_count());
                    if parent.is_some_and(|p| {
                        p.kind() == "binary_operator"
                            && p.child_by_field_name("operator")
                                .is_some_and(|n| text(n, self.source) == "|>")
                            && p.child_by_field_name("right")
                                .is_some_and(|n| n.id() == node.id())
                    }) {
                        arity += 1;
                    }
                    expression.push_str(&format!("/{arity}"));
                }
                if self.language == Language::Erlang {
                    let arity = node
                        .child_by_field_name("args")
                        .map_or(0, |args| args.named_child_count());
                    expression.push_str(&format!("/{arity}"));
                    if let Some(remote) = parent.filter(|p| p.kind() == "remote")
                        && let Some(module) = remote
                            .child_by_field_name("module")
                            .and_then(|n| n.child_by_field_name("module"))
                        && module.kind() == "atom"
                    {
                        expression = format!(
                            "@module:{}#{}",
                            text(module, self.source).trim_matches('\''),
                            expression
                        );
                    }
                }
                if !expression.is_empty() {
                    let relation = if self.language == Language::Erlang
                        && crate::infrastructure::parse::erlang::types::type_context(node)
                    {
                        RelationKind::UsesType
                    } else {
                        RelationKind::Calls
                    };
                    let expanded;
                    let context = if let Some(view) = self.expansion
                        && view.contains(callee.start_byte())
                    {
                        expanded = self.expansion_scope(context, callee)?;
                        &expanded
                    } else {
                        context
                    };
                    if matches!(self.language, Language::C | Language::Cpp) {
                        self.native_call_site(
                            node,
                            callee,
                            parent.is_some_and(|n| n.kind() == "concatenated_string"),
                            context,
                        )?;
                    }
                    if self.language == Language::Cpp {
                        self.cpp_arguments(node, callee, context)?;
                    }
                    self.usage(
                        context,
                        expression,
                        relation,
                        span(super::call_expressions::site(callee)),
                    )?;
                }
            }
        }
        if matches!(self.language, Language::JavaScript | Language::TypeScript) {
            self.hono(node, context)?;
            self.htmx_jsx(node, context)?;
            self.ejs_include(node, context)?;
            self.jsx_reference(node, context)?;
        }
        self.type_use(node, node_kind, context, parent)?;
        match self.language {
            Language::Erlang => self.erlang_facts(node, context)?,
            Language::Elixir => self.elixir_capture(node, context)?,
            Language::Php => self.php_facts(node, context)?,
            Language::Python => {
                self.python_property_read(node, context)?;
                self.python_exports(node, context)?;
                self.callable_values(node, context)?;
            }
            Language::JavaScript | Language::TypeScript => self.callable_values(node, context)?,
            Language::Rust if node_kind != "let_declaration" => return Ok(()),
            _ => {}
        }
        self.variable(node, context)?;
        if self.language == Language::CommonLisp && node_kind == "list_lit" {
            self.lisp_call(node, context)?;
        }
        Ok(())
    }

    pub(super) fn usage(
        &mut self,
        context: &Context,
        expression: String,
        relation: RelationKind,
        location: SourceSpan,
    ) -> Result<()> {
        let expression = if self.language == Language::CommonLisp && expression.starts_with('@') {
            let mut escaped = String::new();
            self.append_signature(&mut escaped, &["@lisp-symbol:", &expression])?;
            escaped
        } else {
            expression
        };
        (self.emit)(Fact::Use(SyntaxUse {
            source: context.source,
            scope: context.scope,
            expression,
            relation,
            span: location,
            condition: context.condition.as_deref().map(str::to_owned),
            type_only: false,
        }))
    }
}
