// Purpose: Normalize callable boundaries and actual argument slots from each source grammar.
// Pattern: Tree-sitter adapter.
// Usage: Declaration lowering and the transfer solver share the same field and slot conventions.
// Related: crates/kodstar-core/src/infrastructure/parse/program.rs, crates/kodstar-core/src/infrastructure/parse/program/values.rs.

use super::{Node, Program, parameter, text};
use crate::{Language, infrastructure::parse::child_kind};
use smallvec::SmallVec;

pub(super) struct Body<'a> {
    pub root: Node<'a>,
    pub tail: bool,
    pub params: Program,
    pub pointers: Vec<String>,
}

pub(super) fn callable<'a>(mut n: Node<'a>, language: Language, source: &[u8]) -> Option<Body<'a>> {
    let mut ir = Program::default();
    let mut pointers = Vec::new();
    let mut tail = matches!(n.kind(), "function_item" | "arrow_function" | "lambda")
        || matches!(
            language,
            Language::CommonLisp
                | Language::Erlang
                | Language::Elixir
                | Language::Scala
                | Language::Ruby
                | Language::Swift
        );
    if language == Language::Erlang {
        n = n.child_by_field_name("clause").unwrap_or(n);
    }
    let mut declaration = n;
    for _ in 0..16 {
        if declaration.child_by_field_name("parameters").is_some() {
            break;
        }
        let Some(inner) = declaration.child_by_field_name("declarator") else {
            break;
        };
        declaration = inner;
    }
    let mut params = declaration.child_by_field_name("parameters");
    let single = declaration.child_by_field_name("parameter");
    let root = match language {
        Language::CommonLisp if n.kind() == "defun" => {
            params = child_kind(n, &["defun_header"])?.child_by_field_name("lambda_list");
            n
        }
        Language::Erlang => {
            params = n.child_by_field_name("args");
            n.child_by_field_name("body")?
        }
        Language::Elixir if n.kind() == "call" => {
            let outer = child_kind(n, &["arguments"])?;
            let mut head = outer.named_child(0)?;
            if head.kind() == "binary_operator" {
                head = head.child_by_field_name("left")?;
            }
            params = child_kind(head, &["arguments"]);
            child_kind(n, &["do_block"]).or_else(|| {
                let keywords = child_kind(outer, &["keywords"])?;
                keywords.named_child(0)?.child_by_field_name("value")
            })?
        }
        Language::Kotlin => {
            params = child_kind(n, &["function_value_parameters"]);
            let root = child_kind(n, &["function_body"])?;
            tail = root.named_child(0).is_some_and(|x| x.kind() != "block");
            root
        }
        Language::Swift => {
            params = Some(n);
            n.child_by_field_name("body")?
        }
        Language::Zig => {
            params = child_kind(n, &["parameters"]);
            n.child_by_field_name("body")?
        }
        _ => n.child_by_field_name("body")?,
    };
    let mut add = |id: Option<Node<'_>>| {
        if let Some(id) = id.filter(|n| n.byte_range().len() <= 1024) {
            let name = text(id, source);
            if name.starts_with('&') && language == Language::CommonLisp {
                ir.partial = true;
            } else {
                ir.params.push(name.to_owned());
            }
        } else {
            ir.partial = true;
            ir.params.push(String::new());
        }
    };
    if let Some(id) = single {
        add(parameter(id));
    } else if let Some(list) = params {
        for p in list.named_children(&mut list.walk()) {
            if p.is_extra() || language == Language::Swift && p.kind() != "parameter" {
                continue;
            }
            if matches!(language, Language::C | Language::Cpp | Language::Go)
                && p.child_by_field_name("declarator")
                    .or_else(|| p.child_by_field_name("type"))
                    .is_some_and(|d| matches!(d.kind(), "pointer_declarator" | "pointer_type"))
                && let Some(id) = parameter(p)
            {
                pointers.push(text(id, source).to_owned());
            }
            if language == Language::Go && p.kind() == "parameter_declaration" {
                let mut count = 0;
                for name in p.children_by_field_name("name", &mut p.walk()) {
                    add(Some(name));
                    count += 1;
                }
                if count == 0 {
                    add(None)
                }
            } else if language == Language::Python && p.kind() == "typed_parameter" {
                let id = p.named_child(0).and_then(parameter);
                if p == list.named_child(0)?
                    && id.is_some_and(|n| matches!(text(n, source), "self" | "cls"))
                    && n.parent()
                        .and_then(|a| a.parent())
                        .is_some_and(|p| p.kind() == "class_definition")
                {
                    continue;
                }
                add(id);
            } else if language == Language::Kotlin && p.kind() == "parameter" {
                add(child_kind(p, &["identifier"]));
            } else if language == Language::C
                && p.kind() == "parameter_declaration"
                && text(p, source) == "void"
            {
                continue;
            } else if matches!(p.kind(), "self_parameter" | "self")
                || language == Language::Python
                    && n.parent()
                        .and_then(|a| a.parent())
                        .is_some_and(|p| p.kind() == "class_definition")
                    && matches!(text(p, source), "self" | "cls")
                    && p == list.named_child(0)?
            {
                // Implicit receivers are not positional actuals at member call sites.
                continue;
            } else {
                add(parameter(p));
            }
        }
    } else if !matches!(
        language,
        Language::Elixir | Language::Ruby | Language::CommonLisp
    ) {
        ir.partial = true;
    }
    Some(Body {
        root,
        params: ir,
        pointers,
        tail,
    })
}

pub(super) struct Call<'a> {
    pub callee: Node<'a>,
    pub args: SmallVec<[Node<'a>; 4]>,
}

pub(super) fn call<'a>(n: Node<'a>, src: &[u8]) -> Option<Call<'a>> {
    let callee = n
        .child_by_field_name("function")
        .or_else(|| n.child_by_field_name("name"))
        .or_else(|| n.child_by_field_name("target"))
        .or_else(|| n.child_by_field_name("method"))
        .or_else(|| n.child_by_field_name("expr"))
        .or_else(|| n.named_child(0))?;
    let group = n
        .child_by_field_name("arguments")
        .or_else(|| n.child_by_field_name("args"))
        .or_else(|| child_kind(n, &["arguments", "value_arguments", "argument_list"]))
        .or_else(|| {
            child_kind(n, &["call_suffix"]).and_then(|s| child_kind(s, &["value_arguments"]))
        })
        .unwrap_or(n);
    let mut args = SmallVec::<[Node<'a>; 4]>::new();
    for arg in group.named_children(&mut group.walk()) {
        if arg == callee || arg.is_extra() {
            continue;
        }
        let value = match arg.kind() {
            "value_argument" | "argument" => arg
                .child_by_field_name("value")
                .or_else(|| arg.named_child(arg.named_child_count().checked_sub(1)? as u32))?,
            _ => arg,
        };
        args.push(value);
    }
    // The runtime receiver of Method.invoke is not a positional
    // parameter of the reflected method.
    let java = n.kind() == "method_invocation"
        && text(callee, src) == "invoke"
        && n.child_by_field_name("object")
            .and_then(|o| o.child_by_field_name("name"))
            .is_some_and(|id| matches!(text(id, src), "getMethod" | "getDeclaredMethod"));
    let clr = n.kind() == "invocation_expression"
        && callee
            .child_by_field_name("name")
            .is_some_and(|id| text(id, src) == "Invoke")
        && callee
            .child_by_field_name("expression")
            .and_then(|v| v.child_by_field_name("function"))
            .and_then(|v| v.child_by_field_name("name"))
            .is_some_and(|id| text(id, src) == "GetMethod");
    if java || clr {
        if args.is_empty() {
            return None;
        }
        args.remove(0);
        if clr {
            let values = args
                .first()?
                .named_children(&mut args.first()?.walk())
                .find(|c| c.kind() == "initializer_expression")?;
            args = values
                .named_children(&mut values.walk())
                .filter(|n| !n.is_extra())
                .collect();
        }
    }
    Some(Call { callee, args })
}
