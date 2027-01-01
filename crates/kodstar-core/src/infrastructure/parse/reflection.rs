// Purpose: Resolve explicit invocations through statically named runtime members.
// Pattern: Language adapters for call expressions.
// Usage: The reference walker records the outer call site, independently of function-value references.
// Related: crates/kodstar-core/src/infrastructure/parse/literals.rs, crates/kodstar-core/src/infrastructure/parse/callable_values.rs.

use super::{Context, Extractor, literals, text};
use crate::{Language, Result};
use tree_sitter::Node;

fn member(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 256
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$'))
}
impl Extractor<'_> {
    pub(super) fn attribute_target(
        &self,
        receiver: Node<'_>,
        attribute: Node<'_>,
    ) -> Result<Option<String>> {
        let Some(name) = literals::literal(attribute, self.source, 0).filter(|n| member(n)) else {
            return Ok(None);
        };
        let mut target = String::new();
        if matches!(
            receiver.kind(),
            "call" | "call_expression" | "new_expression"
        ) {
            let producer = self.call_text(receiver, self.callee(receiver).unwrap_or(receiver))?;
            self.append_signature(&mut target, &["@result:", &producer, "#", &name])?;
        } else {
            let obj = self.reference_text(receiver)?;
            if obj == "<dynamic>()" {
                return Ok(None);
            }
            self.append_signature(&mut target, &[&obj, ".", &name])?;
        }
        Ok(Some(target))
    }

    pub(super) fn indirect_target(
        &self,
        node: Node<'_>,
        callee: Node<'_>,
        context: &Context,
    ) -> Result<Option<String>> {
        if let Some(slots) = &context.injections
            && let Some(target) = slots.member(node, callee, self.source)
        {
            return Ok(Some(target));
        }
        match self.language {
            Language::C | Language::Cpp => {
                if let Some(target) = context
                    .function_addresses
                    .as_ref()
                    .and_then(|map| map.get(&callee.start_byte()))
                {
                    return Ok(Some(format!("@computed:{target}")));
                }
            }
            Language::Python
                if callee.kind() == "call" || context.reflects && callee.kind() == "identifier" =>
            {
                let mut bound = callee;
                // An assigned method retains the receiver at the binding site.
                if bound.kind() == "identifier" {
                    let Some(v) = literals::assigned(bound, self.source) else {
                        return Ok(None);
                    };
                    bound = v;
                }
                if bound.kind() == "call"
                    && bound
                        .child_by_field_name("function")
                        .is_some_and(|v| text(v, self.source) == "getattr")
                    && let Some(args) = bound.child_by_field_name("arguments")
                    && args.named_child_count() == 2
                    && let Some((receiver, key)) = args.named_child(0).zip(args.named_child(1))
                    && let Some(target) = self.attribute_target(receiver, key)?
                {
                    // Relative distance survives embedding and source relocation.
                    return Ok(Some(format!(
                        "@getattr:{}:{target}",
                        super::call_expressions::site(callee).start_byte() - bound.start_byte()
                    )));
                }
            }
            Language::TypeScript | Language::JavaScript => {
                if callee.kind() == "member_expression"
                    && let Some(receiver) = callee.child_by_field_name("object")
                    && let Some(key) = super::injection::inject_key(receiver, self.source)
                    && let Some(name) = callee.child_by_field_name("property")
                {
                    return Ok(Some(format!(
                        "@injected:inject#{}#{key}",
                        self.reference_text(name)?
                    )));
                }
                let pair = match callee.kind() {
                    "subscript_expression" => callee
                        .child_by_field_name("object")
                        .zip(callee.child_by_field_name("index")),
                    "call_expression"
                        if callee
                            .child_by_field_name("function")
                            .is_some_and(|n| text(n, self.source) == "Reflect.get") =>
                    {
                        callee
                            .child_by_field_name("arguments")
                            .and_then(|a| a.named_child(0).zip(a.named_child(1)))
                    }
                    _ => None,
                };
                if let Some((receiver, key)) = pair
                    && let Some(target) = self.attribute_target(receiver, key)?
                {
                    let op = if callee.kind() == "call_expression" {
                        "reflect"
                    } else {
                        "computed"
                    };
                    return Ok(Some(format!("@{op}:{target}")));
                }
            }
            Language::Java if text(callee, self.source) == "invoke" => {
                if let Some(lookup) = node.child_by_field_name("object")
                    && lookup.kind() == "method_invocation"
                    && lookup.child_by_field_name("name").is_some_and(|n| {
                        matches!(text(n, self.source), "getMethod" | "getDeclaredMethod")
                    })
                    && let Some(class) = lookup.child_by_field_name("object")
                    && class.kind() == "class_literal"
                    && let Some(ty) = class.named_child(0)
                    && let Some(key) = lookup
                        .child_by_field_name("arguments")
                        .and_then(|a| a.named_child(0))
                    && let Some(target) = self.attribute_target(ty, key)?
                {
                    return Ok(Some(format!("@computed:{target}")));
                }
            }
            Language::CSharp if callee.kind() == "member_access_expression" => {
                if callee
                    .child_by_field_name("name")
                    .is_some_and(|n| text(n, self.source) == "Invoke")
                    && let Some(lookup) = callee.child_by_field_name("expression")
                    && let Some(method) = lookup.child_by_field_name("function")
                    && method
                        .child_by_field_name("name")
                        .is_some_and(|n| text(n, self.source) == "GetMethod")
                    && let Some(ty) = method
                        .child_by_field_name("expression")
                        .filter(|n| n.kind() == "typeof_expression")
                        .and_then(|n| n.child_by_field_name("type"))
                    && let Some(key) = lookup
                        .child_by_field_name("arguments")
                        .and_then(|a| a.named_child(0))
                        .and_then(|a| a.named_child(0))
                    && let Some(target) = self.attribute_target(ty, key)?
                {
                    return Ok(Some(format!("@computed:{target}")));
                }
            }
            _ => {}
        }
        Ok(None)
    }
}
