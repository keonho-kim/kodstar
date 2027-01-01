// Purpose: Lower explicit framework annotations and literal protocol calls to contract facts.
// Pattern: Syntax adapter.
// Usage: The declaration and use walkers pass original Tree-sitter nodes.
// Related: crates/kodstar-core/src/infrastructure/formats/contracts.rs, crates/kodstar-core/src/application/analysis/resolve/inputs.rs.

use super::{Context, Extractor, span, text};
use crate::domain::{
    diagnostics::Result,
    semantic::{Key, Space},
    web,
};
use tree_sitter::Node;

use super::literals::literal;

pub(super) fn annotation<'a, 's>(node: Node<'a>, source: &'s [u8]) -> (&'s str, Option<Node<'a>>) {
    let value = if node.kind() == "decorator" {
        node.named_child(0).unwrap_or(node)
    } else {
        node
    };
    let label = value
        .child_by_field_name("function")
        .or_else(|| value.child_by_field_name("name"))
        .unwrap_or(value);
    (text(label, source), value.child_by_field_name("arguments"))
}

impl Extractor<'_> {
    pub(super) fn depend(&mut self, ctx: &Context, key: Key, at: Node<'_>) -> Result<()> {
        (self.emit)(key.usage(ctx.source, ctx.scope, span(at), ctx.condition.as_deref()))
    }
    pub(super) fn annotation_contract(
        &mut self,
        node: Node<'_>,
        context: &Context,
        name: &str,
    ) -> Result<()> {
        let (kind, args) = annotation(node, self.source);
        if self.route_attribute(node, context, kind, args.and_then(|v| v.named_child(0)))? {
            return Ok(());
        }
        if matches!(
            kind,
            "UseGuards" | "UsePipes" | "UseInterceptors" | "UseFilters" | "UseMiddleware"
        ) && let Some(args) = args
        {
            for target in args.named_children(&mut args.walk()) {
                if matches!(target.kind(), "identifier" | "member_expression") {
                    self.usage(
                        context,
                        self.reference_text(target)?,
                        crate::RelationKind::References,
                        span(target),
                    )?;
                }
            }
            return Ok(());
        }
        if kind == "Module"
            && let Some(config) = args.and_then(|a| a.named_child(0))
        {
            return self.registrations(config, context);
        }
        let arg = |i| args.and_then(|a| a.named_child(i));
        let first = arg(0);
        let Some(key) = first.map_or_else(
            || Some(name.to_owned()),
            |n| {
                literal(n, self.source, 0).or_else(|| {
                    (n.kind() == "identifier" && kind == "Inject")
                        .then(|| text(n, self.source).to_owned())
                })
            },
        ) else {
            return Ok(());
        };
        if key.len() > 256 {
            return Ok(());
        }
        let contract = match kind {
            "Inject" | "Qualifier" if first.is_some() => {
                return self.depend(context, Space::Service.key(key), node);
            }
            "Injectable" | "Service" | "Repository" | "Component" | "Bean" | "Provides"
                if !key.is_empty() =>
            {
                Space::Service.key(key)
            }
            "EventPattern" | "MessagePattern" | "RabbitListener" | "KafkaListener"
                if first.is_some() =>
            {
                Space::Topic.key(key)
            }
            "GrpcMethod" if let Some(method) = arg(1).and_then(|v| literal(v, self.source, 0)) => {
                Space::Grpc.key(format!("{key}.{method}"))
            }
            "Mutation" | "Query" | "Subscription" if !key.is_empty() => {
                Space::Resolver.key(format!("{kind}.{key}"))
            }
            _ => return Ok(()),
        };
        (self.emit)(contract.provider(context.source, span(node)))
    }

    pub(super) fn contract_call(
        &mut self,
        node: Node<'_>,
        callee: Node<'_>,
        context: &Context,
    ) -> Result<()> {
        if self.language == crate::Language::CSharp && callee.kind() == "member_access_expression" {
            self.service_registration(callee, context)?;
        }
        let callee = text(callee, self.source);
        let (receiver, name) = callee.rsplit_once('.').unwrap_or(("", callee));
        let client = match name {
            "fetch" if receiver.is_empty() => true,
            "get" | "post" | "put" | "delete" | "patch" | "head" | "options"
                if matches!(
                    receiver,
                    "http" | "axios" | "requests" | "client" | "this.http" | "httpx"
                ) =>
            {
                true
            }
            "publish" | "emit" | "send"
                if matches!(
                    receiver,
                    "queue"
                        | "bus"
                        | "broker"
                        | "kafka"
                        | "client"
                        | "producer"
                        | "this.client"
                        | "this.bus"
                ) =>
            {
                false
            }
            "query" | "execute" | "executeQuery" | "executeUpdate" | "rpc" => false,
            "inject" if receiver.is_empty() => false,
            _ => return Ok(()),
        };
        let Some(first) = node
            .child_by_field_name("arguments")
            .and_then(|a| a.named_child(0))
        else {
            return Ok(());
        };
        if client {
            let Some(method) = (if name == "fetch" {
                request_method(first, self.source)
            } else {
                web::method(name)
            }) else {
                return Ok(());
            };
            let (space, url) =
                if first.kind() == "template_string" && text(first, self.source).contains("${") {
                    (Space::ApiPattern, template_path(first, self.source))
                } else {
                    (
                        Space::Api,
                        literal(first, self.source, 0).and_then(|url| web::request_path(&url)),
                    )
                };
            if let Some(path) = url.filter(|v| v.len() <= 2048) {
                self.depend(context, space.key(format!("{method} {path}")), first)?;
            }
            return Ok(());
        }
        let key = if name == "inject" && receiver.is_empty() {
            super::injection::token(first, self.source)
        } else {
            literal(first, self.source, 0)
        };
        let Some(key) = key else {
            return Ok(());
        };
        if matches!(name, "query" | "execute" | "executeQuery" | "executeUpdate") {
            if !key
                .trim_start()
                .split_ascii_whitespace()
                .next()
                .is_some_and(|w| {
                    ["select", "update", "insert", "delete", "with"]
                        .iter()
                        .any(|s| w.eq_ignore_ascii_case(s))
                })
            {
                return Ok(());
            }
            let mut tables = std::collections::BTreeSet::new();
            let parsed = crate::infrastructure::formats::contracts::sql::relations(
                &key,
                |_, _, table, _, _| {
                    tables.insert(table);
                    Ok(())
                },
            );
            if parsed.is_ok() {
                for table in tables {
                    self.depend(context, Space::Sql.key(table), first)?;
                }
            }
            return Ok(());
        }
        if key.len() > 2048 {
            return Ok(());
        }
        let contract = match name {
            "publish" | "emit" | "send"
                if !key.is_empty()
                    && key
                        .chars()
                        .all(|c| c.is_alphanumeric() || "._:/-".contains(c)) =>
            {
                Space::Topic.key(key)
            }
            "inject" => Space::Service.key(key),
            "rpc" if key.contains('.') => Space::Rpc.key(key),
            _ => return Ok(()),
        };
        self.depend(context, contract, first)
    }
}

fn request_method(first: Node<'_>, source: &[u8]) -> Option<&'static str> {
    let Some(options) = first.next_named_sibling() else {
        return Some("GET");
    };
    if options.kind() != "object" {
        return None;
    }
    let mut verb = None;
    for item in options
        .named_children(&mut options.walk())
        .filter(|n| !n.is_extra())
    {
        if item.kind() == "shorthand_property_identifier" && text(item, source) != "method" {
            continue;
        }
        let key = item.child_by_field_name("key")?;
        if key.kind() == "computed_property_name" {
            return None;
        }
        if text(key, source).trim_matches(['\'', '"']) == "method" {
            if verb.is_some() {
                return None;
            }
            verb = Some(web::method(&literal(
                item.child_by_field_name("value")?,
                source,
                0,
            )?)?);
        }
    }
    Some(verb.unwrap_or("GET"))
}

/// A substitution must occupy a complete segment. Never join a dynamic host,
/// path fragment, escaped path or unknown query to a local handler.
fn template_path(node: Node<'_>, src: &[u8]) -> Option<String> {
    if node.byte_range().len() > 2048 {
        return None;
    }
    let mut path = String::new();
    let mut param = false;
    for child in node.named_children(&mut node.walk()) {
        match child.kind() {
            "string_fragment" => {
                let raw = text(child, src);
                if param && !raw.starts_with(['/', '?', '#']) {
                    return None;
                }
                let part = raw.split(['?', '#']).next()?;
                path.push_str(part);
                if part.len() != raw.len() {
                    break;
                }
                param = false;
            }
            "template_substitution"
                if path.ends_with('/')
                    && child.named_child(0).is_some_and(|n| {
                        matches!(n.kind(), "identifier" | "member_expression")
                    }) =>
            {
                path.push_str(":param");
                param = true;
            }
            _ => return None,
        }
    }
    web::pattern(&path)?;
    Some(path)
}
