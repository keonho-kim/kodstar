// Purpose: 단순 함수 템플릿의 값 매개변수와 반환형에 같은 기본형 치환을 적용한다.
// Pattern: Conservative Inference.
// Usage: 직접 호출의 인자식이 또 다른 호출일 때 유일한 템플릿 선언을 확인한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/arguments.rs, crates/kodstar-core/src/infrastructure/parse/cxx/arguments/scope.rs.

use super::{Inference, scope::Seek, text};
use tree_sitter::Node;

const PARAMETERS: usize = 8;

impl Inference<'_> {
    pub(super) fn return_type(&mut self, call: Node<'_>, depth: usize) -> Option<&'static str> {
        let args = call.child_by_field_name("arguments")?;
        if !(1..=16).contains(&args.named_child_count()) {
            return None;
        }
        let callee = call.child_by_field_name("function")?;
        let (name, explicit) = match callee.kind() {
            "identifier" => (callee, None),
            "template_function" => (
                callee.child_by_field_name("name")?,
                Some(callee.child_by_field_name("arguments")?),
            ),
            _ => return None,
        };
        let template = self.find(call, name, Seek::Function)?;
        if template.named_child_count() != 2 {
            return None;
        }
        let generics = template.child_by_field_name("parameters")?;
        let count = generics.named_child_count();
        if !(1..=PARAMETERS).contains(&count) {
            return None;
        }
        let source = self.source;
        let mut names = [""; PARAMETERS];
        let mut cursor = generics.walk();
        for (i, item) in generics.named_children(&mut cursor).enumerate() {
            if item.kind() != "type_parameter_declaration" || item.named_child_count() != 1 {
                return None;
            }
            let ty = text(item.named_child(0)?, source);
            if ty.is_empty() || ty.len() > 256 || names[..i].contains(&ty) {
                return None;
            }
            names[i] = ty;
        }
        let index = |ty: Node<'_>| {
            if ty.kind() != "type_identifier" {
                return None;
            }
            let name = text(ty, source);
            names[..count].iter().position(|&n| n == name)
        };
        let function = template.named_child(1)?;
        if !matches!(function.kind(), "declaration" | "function_definition") {
            return None;
        }
        let result = index(function.child_by_field_name("type")?)?;
        let declarator = function.child_by_field_name("declarator")?;
        if declarator.kind() != "function_declarator"
            || declarator.named_child_count() != 2
            || declarator.child_by_field_name("declarator")?.kind() != "identifier"
        {
            return None;
        }
        let params = declarator.child_by_field_name("parameters")?;
        let arity = params.named_child_count();
        // Unnamed ellipses and defaults need overload viability checks.
        if arity != args.named_child_count() || params.child_count() as usize != 2 * arity + 1 {
            return None;
        }
        let mut values = [None; PARAMETERS];
        let mut fixed = 0;
        if let Some(explicit) = explicit {
            fixed = explicit.named_child_count();
            if fixed == 0 || fixed > count {
                return None;
            }
            let mut cursor = explicit.walk();
            for (i, ty) in explicit.named_children(&mut cursor).enumerate() {
                values[i] = Some(self.scalar(ty, depth)?);
            }
        }
        let mut parameters = params.walk();
        let mut arguments = args.walk();
        for (param, arg) in params
            .named_children(&mut parameters)
            .zip(args.named_children(&mut arguments))
        {
            if param.kind() != "parameter_declaration"
                || param
                    .child_by_field_name("declarator")
                    .is_some_and(|d| d.kind() != "identifier")
            {
                return None;
            }
            let slot = index(param.child_by_field_name("type")?)?;
            let ty = self.expression(arg, depth)?;
            if slot >= fixed && values[slot].replace(ty).is_some_and(|prior| prior != ty) {
                return None;
            }
        }
        if values[..count].contains(&None) {
            return None;
        }
        values[result]
    }
}
