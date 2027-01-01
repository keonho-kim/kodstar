// Purpose: Convert static router calls and dispatch tables into method/path/handler registrations.
// Pattern: Grammar-specific call adapters.
// Usage: Framework syntax dispatch supplies the original AST node and file-local import evidence.
// Related: crates/kodstar-core/src/infrastructure/parse/framework.rs, crates/kodstar-core/src/domain/web/paths.rs.

use super::super::{Extractor, child_kind, literals, text};
use crate::{Language, domain::web};
use tree_sitter::Node;

pub(super) struct Site<'a> {
    pub method: &'static str,
    pub path: String,
    pub target: Node<'a>,
    pub name: Option<String>,
}

fn ident<'a>(n: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    let value = text(n, source).trim_start_matches(['&', ':']);
    (!value.is_empty()
        && value.len() <= 256
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || "_$.:/-".contains(c)))
    .then_some(value)
}

fn verb(s: &str) -> Option<&'static str> {
    if s.len() > 12 {
        return None;
    }
    web::method(&s.to_ascii_lowercase())
}

pub(super) fn registration<'a>(e: &Extractor<'_>, node: Node<'a>) -> Option<Site<'a>> {
    use Language::*;
    let src = e.source;
    let loaded = |family: &str| e.framework.packages.contains(family);
    let get = |i| node.named_child(i);
    let literal = |n| literals::literal(n, src, 0);
    let mut explicit = None;
    let (method, path, target) = match e.language {
        Python if loaded("django") || loaded("starlette") => {
            let function = text(node.child_by_field_name("function")?, src);
            let function = e
                .framework
                .imports
                .get(function)
                .map_or(function, |(_, orig)| orig.as_str());
            if !matches!(function, "path" | "Route" | "django.urls.path") {
                return None;
            }
            let args = node.child_by_field_name("arguments")?;
            let path = literal(args.named_child(0)?)?;
            (
                "ALL",
                format!("/{}", path.trim_start_matches('/')),
                args.named_child(1)?,
            )
        }
        Kotlin
            if loaded("ktor")
                && node.kind() == "call_expression"
                && get(1)?.kind() == "annotated_lambda" =>
        {
            let signature = get(0)?;
            let method = verb(text(signature.named_child(0)?, src))?;
            let part = |expr: Node<'a>| {
                literal(
                    child_kind(expr, &["value_arguments"])?
                        .named_child(0)?
                        .named_child(0)?,
                )
            };
            let mut path = part(signature)?;
            let mut head = node;
            while let Some(parent) = head.parent() {
                head = parent;
                if parent.kind() == "function_declaration" {
                    break;
                }
                if parent.kind() == "call_expression"
                    && let Some(call) = parent.named_child(0)
                    && call.kind() == "call_expression"
                    && call.named_child(0).is_some_and(|n| text(n, src) == "route")
                {
                    path = web::join(&part(call)?, &path)?;
                }
            }
            return Some(Site {
                method,
                path,
                target: node,
                name: None,
            });
        }
        Rust if loaded("axum") => {
            let callee = node.child_by_field_name("function")?;
            if text(callee.child_by_field_name("field")?, src) != "route" {
                return None;
            }
            let args = node.child_by_field_name("arguments")?;
            let wrapper = args.named_child(1)?;
            let method = text(wrapper.child_by_field_name("function")?, src)
                .rsplit("::")
                .next()?;
            (
                verb(method)?,
                literal(args.named_child(0)?)?,
                wrapper.child_by_field_name("arguments")?.named_child(0)?,
            )
        }
        Go | C | Cpp | CSharp | Zig => {
            let func = node.child_by_field_name("function")?;
            let raw = text(func, src);
            let method = raw.rsplit(['.', ':']).next()?;
            let args = node.child_by_field_name("arguments").unwrap_or(node);
            let arg = |i: u32| {
                let n = args.named_child(i + u32::from(args == node))?;
                if n.kind() == "argument" {
                    n.named_child(0)
                } else {
                    Some(n)
                }
            };
            match e.language {
                Go if loaded("net/http") && method == "HandleFunc" => {
                    let route = literal(arg(0)?)?;
                    let (m, path) = match route.split_once(' ') {
                        Some((v, p)) => (verb(v)?, p.into()),
                        None => ("ALL", route),
                    };
                    (m, path, arg(1)?)
                }
                Go if loaded("gin-gonic") || loaded("labstack/echo") || loaded("gofiber") => (
                    verb(method)?,
                    literal(arg(0)?)?,
                    args.named_child(args.named_child_count().checked_sub(1)? as u32)?,
                ),
                C | Cpp if loaded("event2/http.h") && method == "evhttp_set_cb" => {
                    ("ALL", literal(arg(1)?)?, arg(2)?)
                }
                Cpp if loaded("httplib") => (verb(method)?, literal(arg(0)?)?, arg(1)?),
                CSharp if loaded("AspNetCore") => (
                    verb(method.strip_prefix("Map")?)?,
                    literal(arg(0)?)?,
                    arg(1)?,
                ),
                Zig if loaded("httpz") || loaded("http.zig") => {
                    (verb(method)?, literal(arg(0)?)?, arg(1)?)
                }
                _ => return None,
            }
        }
        Swift if loaded("Vapor") => {
            let method = verb(text(get(0)?, src).rsplit('.').next()?)?;
            let args = child_kind(child_kind(node, &["call_suffix"])?, &["value_arguments"])?;
            let mut path = String::new();
            let mut handler = None;
            for arg in args.named_children(&mut args.walk()) {
                let value = arg.child_by_field_name("value")?;
                if arg
                    .child_by_field_name("name")
                    .is_some_and(|v| text(v, src) == "use")
                {
                    handler = Some(value);
                    break;
                }
                path.push('/');
                path.push_str(&literal(value)?);
                if path.len() > 2048 {
                    return None;
                }
            }
            (
                method,
                if path.is_empty() { "/".into() } else { path },
                handler?,
            )
        }
        Php if loaded("Illuminate") && node.kind() == "scoped_call_expression" => {
            if text(node.child_by_field_name("scope")?, src) != "Route" {
                return None;
            }
            let method = verb(text(node.child_by_field_name("name")?, src))?;
            let args = node.child_by_field_name("arguments")?;
            let path = literal(args.named_child(0)?.named_child(0)?)?;
            let handler = args.named_child(1)?.named_child(0)?;
            if handler.kind() == "array_creation_expression" {
                let class = handler.named_child(0)?.named_child(0)?;
                let ty = text(class, src).strip_suffix("::class")?;
                let name = literal(handler.named_child(1)?.named_child(0)?)?;
                if !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                    return None;
                }
                explicit = Some(format!("{ty}::{name}"));
                (method, path, handler)
            } else {
                (method, path, handler)
            }
        }
        Ruby if loaded("sinatra")
            && node.child_by_field_name("block").is_some()
            && node.child_by_field_name("receiver").is_none() =>
        {
            let method = verb(text(node.child_by_field_name("method")?, src))?;
            let path = literal(node.child_by_field_name("arguments")?.named_child(0)?)?;
            return Some(Site {
                method,
                path,
                target: node,
                name: None,
            });
        }
        Elixir => {
            let method = verb(text(node.child_by_field_name("target")?, src))?;
            let args = child_kind(node, &["arguments"])?;
            let parent = node.parent()?;
            if !parent.named_children(&mut parent.walk()).any(|item| {
                item.kind() == "call"
                    && item
                        .child_by_field_name("target")
                        .is_some_and(|v| text(v, src) == "use")
                    && child_kind(item, &["arguments"])
                        .and_then(|n| n.named_child(0))
                        .is_some_and(|v| text(v, src) == "Phoenix.Router")
            }) {
                return None;
            }
            let class = ident(args.named_child(1)?, src)?;
            let action = args.named_child(2)?;
            explicit = Some(format!("{class}.{}", ident(action, src)?));
            (method, literal(args.named_child(0)?)?, action)
        }
        Erlang if node.kind() == "tuple" => {
            let path = literal(get(0)?)?;
            let module = ident(get(1)?, src)?;
            let mut outer = node;
            while !matches!(outer.kind(), "remote" | "function_clause") {
                outer = outer.parent()?;
            }
            if !text(outer, src).starts_with("cowboy_router:compile(") {
                return None;
            }
            explicit = Some(format!("@module:{module}#init/2"));
            ("ALL", path, get(1)?)
        }
        CommonLisp
            if node.kind() == "list_lit"
                && text(get(0)?, src)
                    .eq_ignore_ascii_case("hunchentoot:create-prefix-dispatcher") =>
        {
            ("ALL", literal(get(1)?)?, get(2)?.named_child(0)?)
        }
        _ => return None,
    };
    web::pattern(&path)?;
    let name = match explicit {
        Some(name) => name,
        None => ident(target, src)?.to_owned(),
    };
    Some(Site {
        method,
        path,
        target,
        name: Some(name),
    })
}
