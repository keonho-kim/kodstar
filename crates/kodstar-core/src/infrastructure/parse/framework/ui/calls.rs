// Purpose: Model static lifecycle, injection, RPC and messaging calls in component code.
// Pattern: Syntax adapter.
// Usage: UI dispatch passes call expressions with the active lexical owner.
// Related: crates/kodstar-core/src/infrastructure/parse/framework/ui.rs, crates/kodstar-core/src/application/analysis/resolve/semantic.rs.

use super::{Context, Edge, Extractor, Result, Space, hook, lifecycle, literals, span, text};
use crate::domain::web;
use tree_sitter::Node;

impl Extractor<'_> {
    pub(super) fn ui_call(&mut self, n: Node<'_>, ctx: &Context) -> Result<()> {
        let Some((callee, args)) = n
            .child_by_field_name("function")
            .zip(n.child_by_field_name("arguments"))
        else {
            return Ok(());
        };
        if self.framework.component && text(callee, self.source).contains("on") {
            self.consumed_callback(callee, ctx)?;
        }
        if !self.framework.clients.is_empty() {
            self.hono_client(callee, ctx)?;
        }
        let Some(first) = args.named_child(0) else {
            return Ok(());
        };
        let raw = text(callee, self.source);
        if let Some(key) = hook(&self.framework, raw) {
            if key == "useContext" && first.kind() == "identifier" {
                self.usage(
                    ctx,
                    self.reference_text(first)?,
                    Edge::DependsOn,
                    span(first),
                )?;
            } else if lifecycle(key) && first.kind() == "identifier" {
                self.usage(
                    ctx,
                    self.reference_text(first)?,
                    Edge::EventHandler,
                    span(first),
                )?;
            } else if matches!(key, "provide" | "inject")
                && let Some(token) = literals::literal(first, self.source, 0)
            {
                let keyspace = Space::Context.key(token);
                if key == "provide" {
                    (self.emit)(keyspace.provider(ctx.source, span(first)))?;
                } else {
                    self.depend(ctx, keyspace, first)?;
                }
            }
        }
        if let Some((obj, method)) = raw.rsplit_once('.') {
            if self.framework.packages.contains("hono")
                && matches!(method, "set" | "get")
                && let Some(name) = literals::literal(first, self.source, 0)
                    .filter(|v| !v.is_empty() && v.len() <= 256 && !v.starts_with('/'))
                && Self::is_context(n, obj, self.source)
            {
                let channel = Space::Channel.key(format!("hono:{name}"));
                if method == "set" {
                    (self.emit)(channel.provider(ctx.source, span(first)))?;
                } else {
                    self.depend(ctx, channel, first)?;
                }
            }
            if matches!(method, "on" | "subscribe" | "once")
                && matches!(
                    obj,
                    "bus" | "queue" | "broker" | "consumer" | "kafka" | "client"
                )
                && let Some(name) = literals::literal(first, self.source, 0)
                && let Some(handler) = args.named_child(1).filter(|h| h.kind() == "identifier")
            {
                (self.emit)(Space::Topic.key(name).provider(ctx.source, span(first)))?;
                self.usage(
                    ctx,
                    self.reference_text(handler)?,
                    Edge::EventHandler,
                    span(handler),
                )?;
            }
        }
        Ok(())
    }

    fn is_context(mut node: Node<'_>, name: &str, source: &[u8]) -> bool {
        while let Some(parent) = node.parent() {
            if let Some(params) = parent
                .child_by_field_name("parameters")
                .or_else(|| parent.child_by_field_name("parameter"))
            {
                let value = if params.kind() == "identifier" {
                    Some(params)
                } else {
                    params.named_child(0)
                };
                return value.is_some_and(|p| {
                    let param = p.child_by_field_name("pattern").unwrap_or(p);
                    text(param, source) == name
                });
            }
            node = parent;
        }
        false
    }

    fn hono_client(&mut self, n: Node<'_>, ctx: &Context) -> Result<()> {
        let Some(property) = n.child_by_field_name("property") else {
            return Ok(());
        };
        let Some(method) = text(property, self.source)
            .strip_prefix('$')
            .and_then(web::method)
        else {
            return Ok(());
        };
        let Some(mut current) = n.child_by_field_name("object") else {
            return Ok(());
        };
        let mut parts = smallvec::SmallVec::<[String; 6]>::new();
        while matches!(current.kind(), "member_expression" | "subscript_expression") {
            if parts.len() >= 128 {
                return Ok(());
            }
            let value = if let Some(property) = current.child_by_field_name("property") {
                text(property, self.source).to_owned()
            } else if let Some(key) = current
                .child_by_field_name("index")
                .and_then(|i| literals::literal(i, self.source, 0))
            {
                key
            } else {
                return Ok(());
            };
            if value.len() > 256 || value.contains('/') {
                return Ok(());
            }
            parts.push(value);
            let Some(object) = current.child_by_field_name("object") else {
                return Ok(());
            };
            current = object;
        }
        let Some(base) = self.framework.clients.get(text(current, self.source)) else {
            return Ok(());
        };
        parts.reverse();
        if parts.last().is_some_and(|p| p == "index") {
            parts.pop();
        }
        if let Some(path) = web::join(base, &format!("/{}", parts.join("/")))
            && web::pattern(&path).is_some()
        {
            self.depend(ctx, Space::Handler.key(format!("{method} {path}")), n)?;
        }
        Ok(())
    }
}
