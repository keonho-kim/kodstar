// Purpose: Encode a chain of invocation scopes without recursive receiver descent.
// Pattern: Explicit continuation stack.
// Usage: 참조·반환/지역 binding 추출기가 호출 표현을 요청.
// Related: crates/kodstar-core/src/infrastructure/parse/references.rs, crates/kodstar-core/src/infrastructure/parse/return_values.rs, crates/kodstar-core/src/infrastructure/parse/spelling.rs.

use crate::domain::diagnostics::Result;
use crate::domain::languages::Language;
use crate::infrastructure::parse::{Extractor, text};
use tree_sitter::Node;

impl Extractor<'_> {
    pub(super) fn call_text<'a>(&self, mut node: Node<'a>, mut callee: Node<'a>) -> Result<String> {
        // Emit open continuations as we descend. The reverse sequence of
        // member names closes them in source order without re-copying prefixes.
        let mut suffix = smallvec::SmallVec::<[Node<'a>; 4]>::new();
        let mut spelling = String::new();
        loop {
            if self.language == Language::Java && node.kind() == "method_invocation" {
                self.java_arguments(node, &mut spelling)?;
            }
            let parts = match self.language {
                Language::Java => node
                    .child_by_field_name("object")
                    .zip(node.child_by_field_name("name")),
                Language::CSharp if callee.kind() == "member_access_expression" => callee
                    .child_by_field_name("expression")
                    .zip(callee.child_by_field_name("name")),
                Language::Kotlin if callee.kind() == "navigation_expression" => {
                    callee.named_child(0).zip(callee.named_child(1))
                }
                Language::Swift if callee.kind() == "navigation_expression" => {
                    callee.child_by_field_name("target").zip(
                        callee
                            .child_by_field_name("suffix")
                            .and_then(|v| v.child_by_field_name("suffix")),
                    )
                }
                Language::Python if callee.kind() == "attribute" => callee
                    .child_by_field_name("object")
                    .zip(callee.child_by_field_name("attribute")),
                Language::TypeScript | Language::JavaScript
                    if callee.kind() == "member_expression" =>
                {
                    callee
                        .child_by_field_name("object")
                        .zip(callee.child_by_field_name("property"))
                }
                Language::Php
                    if matches!(
                        node.kind(),
                        "member_call_expression" | "nullsafe_member_call_expression"
                    ) =>
                {
                    node.child_by_field_name("object")
                        .zip(node.child_by_field_name("name"))
                }
                _ => None,
            };
            let Some((receiver, member)) =
                parts.filter(|(obj, _)| self.config.calls.contains(&obj.kind()))
            else {
                let target = self.call_target(node, callee)?;
                if spelling.is_empty() {
                    return Ok(target);
                }
                self.append_signature(&mut spelling, &[&target])?;
                break;
            };
            let next = self.callee(receiver).unwrap_or(receiver);
            if self.language == Language::Python
                && text(next, self.source) == "super"
                && receiver
                    .child_by_field_name("arguments")
                    .is_some_and(|n| n.named_child_count() == 0)
            {
                self.append_signature(&mut spelling, &["@super:", &self.reference_text(member)?])?;
                break;
            }
            self.append_signature(&mut spelling, &["@result:"])?;
            suffix.push(member);
            node = receiver;
            callee = next;
        }
        for member in suffix.into_iter().rev() {
            self.append_signature(&mut spelling, &["#", &self.reference_text(member)?])?;
        }
        Ok(spelling)
    }
    fn call_target(&self, node: Node<'_>, callee: Node<'_>) -> Result<String> {
        if self.language == Language::Scala && node.kind() == "instance_expression" {
            let mut result = String::new();
            self.append_signature(
                &mut result,
                &["@constructor:", &self.reference_text(callee)?],
            )?;
            return Ok(result);
        }
        if self.language == Language::Ruby
            && node.kind() == "call"
            && node
                .child_by_field_name("method")
                .is_some_and(|n| text(n, self.source) == "new")
            && let Some(owner) = node
                .child_by_field_name("receiver")
                .filter(|n| matches!(n.kind(), "constant" | "scope_resolution"))
        {
            let mut result = String::new();
            self.append_signature(
                &mut result,
                &["@constructor:", &self.reference_text(owner)?],
            )?;
            return Ok(result);
        }
        if matches!(self.language, Language::Java | Language::CSharp)
            && node.kind() == "object_creation_expression"
        {
            let ty = node.child_by_field_name("type").unwrap_or(callee);
            let mut result = String::new();
            self.append_signature(&mut result, &["@constructor:", &self.reference_text(ty)?])?;
            return Ok(result);
        }
        if self.language == Language::Php {
            if node.kind() == "function_call_expression" && callee.kind() == "variable_name" {
                return Ok("<dynamic>()".into());
            }
            if node.kind() == "object_creation_expression" {
                let name = self.reference_text(callee)?;
                let mut result = String::new();
                self.append_signature(&mut result, &["@php-new:", &name])?;
                return Ok(result);
            }
            if node.kind() == "scoped_call_expression"
                && let (Some(scope), Some(name)) = (
                    node.child_by_field_name("scope"),
                    node.child_by_field_name("name"),
                )
            {
                let mut result = String::new();
                self.append_signature(
                    &mut result,
                    &[
                        &self.reference_text(scope)?,
                        "::",
                        &self.reference_text(name)?,
                    ],
                )?;
                return Ok(result);
            }
        }
        if self.language == Language::Php
            && matches!(
                node.kind(),
                "member_call_expression" | "nullsafe_member_call_expression"
            )
            && let (Some(object), Some(name)) = (
                node.child_by_field_name("object"),
                node.child_by_field_name("name"),
            )
        {
            let mut target = String::new();
            self.append_signature(
                &mut target,
                &[
                    &self.reference_text(object)?,
                    "::",
                    &self.reference_text(name)?,
                ],
            )?;
            return Ok(target);
        }
        let name = self.reference_text(callee)?;
        if matches!(self.config.call_field, "name" | "method")
            && let Some(object) = node
                .child_by_field_name("object")
                .or_else(|| node.child_by_field_name("receiver"))
        {
            let receiver = self.reference_text(object)?;
            let mut expression = String::new();
            self.append_signature(&mut expression, &[&receiver, ".", &name])?;
            return Ok(expression);
        }
        Ok(name)
    }
}

/// Nested receiver calls share a start offset. The member token distinguishes
/// their continuations while preserving the span of ordinary calls.
pub(super) fn site(callee: Node<'_>) -> Node<'_> {
    if matches!(callee.kind(), "call" | "call_expression") {
        return callee.child_by_field_name("arguments").unwrap_or(callee);
    }
    let (object, field) = match callee.kind() {
        "attribute" => ("object", "attribute"),
        "member_expression" => ("object", "property"),
        "member_access_expression" => ("expression", "name"),
        _ => return callee,
    };
    if callee.child_by_field_name(object).is_some_and(|v| {
        matches!(
            v.kind(),
            "call"
                | "new_expression"
                | "call_expression"
                | "invocation_expression"
                | "object_creation_expression"
        )
    }) {
        callee.child_by_field_name(field).unwrap_or(callee)
    } else {
        callee
    }
}
