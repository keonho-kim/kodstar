// Purpose: Normalize route decorators, attributes and their enclosing path prefixes.
// Pattern: Declaration adapter.
// Usage: Declaration extraction and existing Java and TypeScript annotation walkers share the same path logic.
// Related: crates/kodstar-core/src/infrastructure/parse/contracts.rs, crates/kodstar-core/src/infrastructure/parse/framework.rs.

use super::super::{Context, Extractor, child_kind, contracts::annotation, literals, text};
use crate::{Language, Result, domain::web};
use tree_sitter::Node;

fn arguments<'a, 's>(node: Node<'a>, src: &'s [u8]) -> Option<(&'s str, Option<Node<'a>>)> {
    match node.kind() {
        "attribute" => {
            let kind = text(
                node.child_by_field_name("name")
                    .or_else(|| node.named_child(0))?,
                src,
            );
            let arg = node
                .child_by_field_name("arguments")
                .or_else(|| child_kind(node, &["attribute_argument_list"]))
                .and_then(|n| n.named_child(0))
                .and_then(|v| {
                    if v.kind() == "attribute_argument" {
                        v.named_child(0)
                    } else {
                        Some(v)
                    }
                });
            Some((kind, arg))
        }
        "annotation"
            if node
                .named_child(0)
                .is_some_and(|n| n.kind() == "constructor_invocation") =>
        {
            let init = node.named_child(0)?;
            let arg = child_kind(init, &["value_arguments"])
                .and_then(|v| v.named_child(0))
                .and_then(|a| a.named_child(0));
            Some((text(init.named_child(0)?, src), arg))
        }
        "annotation" | "decorator" => {
            let (label, args) = annotation(node, src);
            Some((label, args.and_then(|v| v.named_child(0))))
        }
        _ => None,
    }
}
fn prefix(node: Node<'_>, src: &[u8]) -> Option<String> {
    let mut current = node.parent();
    while let Some(owner) = current {
        if matches!(
            owner.kind(),
            "class_declaration" | "abstract_class_declaration" | "object_definition"
        ) {
            for container in [
                Some(owner),
                owner.parent().filter(|n| n.kind() == "export_statement"),
                owner
                    .named_child(0)
                    .filter(|n| matches!(n.kind(), "modifiers" | "attribute_list")),
            ]
            .into_iter()
            .flatten()
            {
                for item in container.named_children(&mut container.walk()) {
                    if let Some(("Controller" | "RequestMapping" | "Route" | "Path", Some(n))) =
                        arguments(item, src)
                    {
                        return literals::literal(n, src, 0);
                    }
                }
            }
            break;
        }
        current = owner.parent();
    }
    Some(String::new())
}

impl Extractor<'_> {
    pub(in crate::infrastructure::parse) fn route_attribute(
        &mut self,
        attr: Node<'_>,
        ctx: &Context,
        label: &str,
        arg: Option<Node<'_>>,
    ) -> Result<bool> {
        let verb = match label {
            "Get" | "Post" | "Put" | "Delete" | "Patch" | "Head" | "Options" => label,
            "GET" | "POST" | "PUT" | "DELETE" | "PATCH" | "HEAD" | "OPTIONS"
                if self.language == Language::Java =>
            {
                label
            }
            name if name.ends_with("Mapping") => name.trim_end_matches("Mapping"),
            name if name.starts_with("Http") => name.trim_start_matches("Http"),
            name if name.starts_with("cask.") => name.trim_start_matches("cask."),
            _ => return Ok(false),
        };
        let Some(method) = web::method(&verb.to_ascii_uppercase()) else {
            return Ok(false);
        };
        let Some(base) = prefix(attr, self.source) else {
            return Ok(true);
        };
        let path = if let Some(n) = arg {
            let Some(v) = literals::literal(n, self.source, 0) else {
                return Ok(true);
            };
            v
        } else if self.language == Language::Java
            && verb == label
            && label.as_bytes().iter().all(u8::is_ascii_uppercase)
        {
            let mut path = String::new();
            if let Some(parent) = attr.parent() {
                for entry in parent.named_children(&mut parent.walk()) {
                    if let Some(("Path", Some(argument))) = arguments(entry, self.source) {
                        let Some(v) = literals::literal(argument, self.source, 0) else {
                            return Ok(true);
                        };
                        path = v;
                    }
                }
            }
            path
        } else {
            String::new()
        };
        let path = format!(
            "/{}",
            [base.trim_matches('/'), path.trim_start_matches('/')]
                .into_iter()
                .filter(|p| !p.is_empty())
                .collect::<Vec<_>>()
                .join("/")
        );
        let mut path = path;
        if self.language == Language::CSharp && path.contains('[') {
            let mut node = attr;
            while let Some(parent) = node.parent() {
                node = parent;
                if let Some(name) = node.child_by_field_name("name") {
                    let name = text(name, self.source);
                    if node.kind() == "method_declaration" {
                        path = path.replace("[action]", name);
                    }
                    if node.kind() == "class_declaration" {
                        path = path.replace(
                            "[controller]",
                            name.strip_suffix("Controller").unwrap_or(name),
                        );
                        break;
                    }
                }
            }
        }
        self.endpoint(ctx.source, method, &path, attr)?;
        Ok(true)
    }

    pub(super) fn endpoint_annotations(&mut self, node: Node<'_>, ctx: &Context) -> Result<()> {
        match self.language {
            Language::Python => {
                if let Some(wrap) = node.parent().filter(|n| n.kind() == "decorated_definition") {
                    for decorator in wrap
                        .named_children(&mut wrap.walk())
                        .filter(|n| n.kind() == "decorator")
                    {
                        let Some(call) = decorator.named_child(0) else {
                            continue;
                        };
                        let Some(f) = call.child_by_field_name("function") else {
                            continue;
                        };
                        let Some((app, name)) = text(f, self.source).rsplit_once('.') else {
                            continue;
                        };
                        let Some(base) = self.framework.router(app, call, self.source) else {
                            continue;
                        };
                        let Some(args) = call.child_by_field_name("arguments") else {
                            continue;
                        };
                        let Some(literal) = args
                            .named_child(0)
                            .and_then(|n| literals::literal(n, self.source, 0))
                        else {
                            continue;
                        };
                        let Some(path) = web::join(base, &literal) else {
                            continue;
                        };
                        if matches!(name, "route" | "api_route") {
                            let methods = args.named_children(&mut args.walk()).find(|a| {
                                a.child_by_field_name("name")
                                    .is_some_and(|v| text(v, self.source) == "methods")
                            });
                            if let Some(m) = methods {
                                if let Some(list) = m
                                    .child_by_field_name("value")
                                    .filter(|l| matches!(l.kind(), "list" | "tuple"))
                                {
                                    for item in list.named_children(&mut list.walk()) {
                                        if let Some(method) =
                                            literals::literal(item, self.source, 0)
                                                .as_deref()
                                                .and_then(web::method)
                                        {
                                            self.endpoint(ctx.source, method, &path, decorator)?;
                                        }
                                    }
                                }
                            } else {
                                self.endpoint(ctx.source, "GET", &path, decorator)?;
                            }
                        } else if let Some(verb) = web::method(name) {
                            self.endpoint(ctx.source, verb, &path, decorator)?;
                        }
                    }
                }
            }
            Language::Rust if node.kind() == "function_item" => {
                let mut prev = node.prev_named_sibling();
                while let Some(item) = prev.filter(|i| i.kind() == "attribute_item" || i.is_extra())
                {
                    prev = item.prev_named_sibling();
                    let Some(attr) = item.named_child(0) else {
                        continue;
                    };
                    let Some(name) = attr.named_child(0) else {
                        continue;
                    };
                    let raw = text(name, self.source);
                    if !["actix_web", "rocket"].iter().any(|p| {
                        self.framework.packages.contains(*p)
                            || raw.strip_prefix(p).is_some_and(|s| s.starts_with("::"))
                    }) {
                        continue;
                    }
                    let Some(method) = raw.rsplit("::").next().and_then(web::method) else {
                        continue;
                    };
                    if let Some(path) = attr
                        .child_by_field_name("arguments")
                        .and_then(|a| a.named_child(0))
                        .and_then(|n| literals::literal(n, self.source, 0))
                    {
                        let mut path = path;
                        if self.language == Language::CSharp && path.contains('[') {
                            let mut node = attr;
                            while let Some(parent) = node.parent() {
                                node = parent;
                                if let Some(name) = node.child_by_field_name("name") {
                                    let name = text(name, self.source);
                                    if node.kind() == "method_declaration" {
                                        path = path.replace("[action]", name);
                                    }
                                    if node.kind() == "class_declaration" {
                                        path = path.replace(
                                            "[controller]",
                                            name.strip_suffix("Controller").unwrap_or(name),
                                        );
                                        break;
                                    }
                                }
                            }
                        }
                        self.endpoint(ctx.source, method, &path, attr)?;
                    }
                }
            }
            Language::Scala | Language::Kotlin | Language::CSharp
                if node.kind().contains("function") || node.kind() == "method_declaration" =>
            {
                for item in node.named_children(&mut node.walk()) {
                    if matches!(item.kind(), "modifiers" | "attribute_list") {
                        for attr in item.named_children(&mut item.walk()) {
                            if let Some((kind, arg)) = arguments(attr, self.source) {
                                self.route_attribute(attr, ctx, kind, arg)?;
                            }
                        }
                    } else if let Some((kind, arg)) = arguments(item, self.source) {
                        self.route_attribute(item, ctx, kind, arg)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}
