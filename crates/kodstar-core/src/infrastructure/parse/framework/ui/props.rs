// Purpose: Derive prop callbacks only from explicit values and proven formal uses.
// Pattern: Two-sided component contract.
// Usage: The UI walker supplies JSX attributes, inline closures and direct callback invocations.
// Related: crates/kodstar-core/src/application/analysis/resolve/semantic.rs, crates/kodstar-core/src/infrastructure/parse/framework/ui.rs.

use super::{Context, Edge, Extractor, Fact, Result, Space, event, literals, semantic, span, text};
use crate::domain::facts::SyntaxUse;
use tree_sitter::Node;

impl Extractor<'_> {
    pub(super) fn property(&mut self, n: Node<'_>, ctx: &Context) -> Result<()> {
        let Some((key, value)) = n.named_child(0).zip(n.named_child(1)) else {
            return Ok(());
        };
        let key = text(key, self.source);
        if key == "href"
            && self.framework.packages.contains("next")
            && let Some(path) = literals::literal(value, self.source, 0)
            && let Some(path) = crate::domain::web::request_path(&path)
        {
            self.depend(ctx, Space::Navigation.key(format!("GET {path}")), value)?;
        }
        if value.kind() != "jsx_expression" {
            return Ok(());
        }
        let Some(id) = value
            .named_child(0)
            .filter(|n| matches!(n.kind(), "identifier" | "member_expression"))
        else {
            return Ok(());
        };
        let spelling = text(id, self.source);
        if event(key) {
            self.passed_callback(n, ctx.source, ctx.scope, Some(id))?;
            if self.consumed_callback(id, ctx)? {
                return Ok(());
            }
        }
        let role = if event(key) {
            Edge::EventHandler
        } else {
            Edge::References
        };
        if let Some(target) = self.framework.ui.get(id, spelling, self.source) {
            (self.emit)(semantic::local(
                ctx.source,
                ctx.scope,
                target,
                role,
                span(id),
            ))?;
        } else if event(key) || self.framework.imports.contains_key(spelling) {
            let raw = self.reference_text(id)?;
            let expression = if matches!(key, "action" | "formAction") {
                format!("@action:{raw}")
            } else {
                raw
            };
            self.usage(ctx, expression, role, span(id))?;
        }
        Ok(())
    }

    pub(super) fn passed_callback(
        &mut self,
        attr: Node<'_>,
        source: u32,
        scope: u32,
        value: Option<Node<'_>>,
    ) -> Result<()> {
        let Some(tag) = attr.parent().and_then(|p| p.child_by_field_name("name")) else {
            return Ok(());
        };
        let component = text(tag, self.source);
        if !component.starts_with(char::is_uppercase) || component.contains('#') {
            return Ok(());
        }
        let Some(key) = attr.named_child(0) else {
            return Ok(());
        };
        let prop = text(key, self.source);
        if !event(prop) {
            return Ok(());
        }
        let handler = value.map(|n| text(n, self.source)).unwrap_or("");
        if component.len() + prop.len() + handler.len() > 768 || handler.contains('#') {
            return Ok(());
        }
        (self.emit)(Fact::Use(SyntaxUse {
            source,
            scope,
            expression: format!("@callback:{component}#{prop}#{handler}"),
            relation: Edge::EventHandler,
            span: span(value.unwrap_or(key)),
            condition: None,
            type_only: false,
        }))
    }

    pub(super) fn consumed_callback(&mut self, callee: Node<'_>, ctx: &Context) -> Result<bool> {
        let raw = text(callee, self.source);
        let (owner, key) = raw
            .rsplit_once('.')
            .map_or((None, raw), |(obj, key)| (Some(obj), key));
        if !event(key) || key.len() > 256 {
            return Ok(false);
        }
        let mut current = callee;
        while let Some(parent) = current.parent() {
            current = parent;
            if !matches!(
                current.kind(),
                "function_declaration"
                    | "function_expression"
                    | "arrow_function"
                    | "method_definition"
            ) {
                continue;
            }
            let Some(mut param) = current
                .child_by_field_name("parameters")
                .and_then(|args| args.named_child(0))
                .or_else(|| current.child_by_field_name("parameter"))
            else {
                return Ok(false);
            };
            param = param.child_by_field_name("pattern").unwrap_or(param);
            let external = if let Some(obj) = owner {
                if param.kind() != "identifier" || text(param, self.source) != obj {
                    return Ok(false);
                }
                key
            } else if param.kind() == "object_pattern" {
                let Some(prop) = param.named_children(&mut param.walk()).find(|v| {
                    let local = v.child_by_field_name("value").unwrap_or(*v);
                    text(local, self.source) == key
                }) else {
                    return Ok(false);
                };
                text(prop.child_by_field_name("key").unwrap_or(prop), self.source)
            } else {
                return Ok(false);
            };
            (self.emit)(Space::Prop.key(external).provider(ctx.source, span(callee)))?;
            return Ok(true);
        }
        Ok(false)
    }
}
