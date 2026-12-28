// Purpose: C++ 호출 전에 보이는 명시적 지역 변수·매개변수와 타입 별칭만 찾는다.
// Pattern: Bounded Lexical Search.
// Usage: 인자형과 템플릿 반환형을 결정할 때 같은 AST 안에서 선언을 조회한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/arguments.rs, crates/kodstar-core/src/infrastructure/parse/cxx/arguments/templates.rs.

use super::{Inference, text};
use tree_sitter::Node;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Seek {
    Value,
    Alias,
    Function,
}

pub(super) fn primitive(ty: &str) -> Option<&'static str> {
    match ty {
        "int" => Some("int"),
        "short" | "short int" | "signed short" | "signed short int" => Some("short"),
        "float" => Some("float"),
        "double" => Some("double"),
        "char" => Some("char"),
        "bool" => Some("bool"),
        _ => None,
    }
}

fn name(mut node: Node<'_>) -> Option<Node<'_>> {
    for _ in 0..8 {
        if matches!(node.kind(), "identifier" | "type_identifier") {
            return Some(node);
        }
        node = super::super::declarators::nested(node)?;
    }
    None
}

impl Inference<'_> {
    pub(super) fn variable(&mut self, word: Node<'_>, depth: usize) -> Option<&'static str> {
        let declaration = self.find(word, word, Seek::Value)?;
        let mut declarator = declaration.child_by_field_name("declarator")?;
        let init = declarator.child_by_field_name("value");
        if declarator.kind() == "init_declarator" {
            declarator = declarator.child_by_field_name("declarator")?;
        }
        if declarator.kind() != "identifier" {
            return None;
        }
        let ty = declaration.child_by_field_name("type")?;
        if text(ty, self.source) == "auto" {
            return self.expression(init?, depth);
        }
        self.scalar(ty, depth)
    }

    pub(super) fn scalar(&mut self, mut ty: Node<'_>, depth: usize) -> Option<&'static str> {
        self.step()?;
        if depth >= 8 || ty.has_error() {
            return None;
        }
        if ty.kind() == "type_descriptor" {
            if ty.child_by_field_name("declarator").is_some() {
                return None;
            }
            ty = ty.child_by_field_name("type")?;
        }
        if matches!(ty.kind(), "primitive_type" | "sized_type_specifier") {
            return primitive(text(ty, self.source));
        }
        if ty.kind() != "type_identifier" {
            return None;
        }
        let alias = self.find(ty, ty, Seek::Alias)?;
        if alias.kind() == "type_definition"
            && alias.child_by_field_name("declarator")?.kind() != "type_identifier"
        {
            return None;
        }
        self.scalar(alias.child_by_field_name("type")?, depth + 1)
    }

    pub(super) fn find<'tree>(
        &mut self,
        mut at: Node<'tree>,
        needle: Node<'_>,
        seek: Seek,
    ) -> Option<Node<'tree>> {
        let key = text(needle, self.source);
        if key.is_empty() || key.len() > 256 {
            return None;
        }
        let mut found = None;
        while let Some(parent) = at.parent() {
            self.step()?;
            match parent.kind() {
                "compound_statement" | "declaration_list" | "translation_unit"
                | "preproc_ifdef" | "preproc_if" => {
                    let mut prev = at.prev_named_sibling();
                    while let Some(item) = prev {
                        self.step()?;
                        prev = item.prev_named_sibling();
                        let declaration = match item.kind() {
                            "alias_declaration"
                            | "type_definition"
                            | "declaration"
                            | "function_definition" => item,
                            "template_declaration" => {
                                item.named_child(item.named_child_count().checked_sub(1)? as u32)?
                            }
                            "preproc_def" | "preproc_function_def" => {
                                if text(item.child_by_field_name("name")?, self.source) == key {
                                    return None;
                                }
                                continue;
                            }
                            // A header or a linkage block may add an overload
                            // to the candidate set unseen by this local walk.
                            "preproc_include" | "linkage_specification" | "import_declaration"
                                if seek == Seek::Function =>
                            {
                                return None;
                            }
                            "preproc_ifdef" | "preproc_if" | "preproc_else" | "preproc_elif"
                            | "using_declaration" | "enum_specifier" | "ERROR" => return None,
                            "struct_specifier" | "class_specifier" | "union_specifier" => {
                                if item
                                    .child_by_field_name("name")
                                    .is_some_and(|n| text(n, self.source) == key)
                                {
                                    return None;
                                }
                                continue;
                            }
                            _ => continue,
                        };
                        if !self.declares(declaration, key)? {
                            continue;
                        }
                        if item.has_error() || found.is_some() {
                            return None;
                        }
                        match seek {
                            Seek::Value
                                if item.kind() == "declaration"
                                    && parent.kind() == "compound_statement" =>
                            {
                                return Some(item);
                            }
                            Seek::Alias
                                if matches!(
                                    item.kind(),
                                    "alias_declaration" | "type_definition"
                                ) =>
                            {
                                return Some(item);
                            }
                            Seek::Function if item.kind() == "template_declaration" => {
                                found = Some(item)
                            }
                            _ => return None,
                        }
                    }
                    if parent.kind() != "compound_statement" {
                        return found;
                    }
                }
                "function_definition" => {
                    let f = parent.child_by_field_name("declarator")?;
                    if f.kind() != "function_declarator"
                        || f.child_by_field_name("declarator")?.kind() != "identifier"
                    {
                        return None;
                    }
                    let params = f.child_by_field_name("parameters")?;
                    let mut cursor = params.walk();
                    for param in params.named_children(&mut cursor) {
                        self.step()?;
                        if let Some(d) = param.child_by_field_name("declarator")
                            && text(name(d)?, self.source) == key
                        {
                            return (seek == Seek::Value).then_some(param);
                        }
                    }
                    if seek == Seek::Value || text(name(f)?, self.source) == key {
                        return None;
                    }
                }
                "declaration" | "init_declarator" | "alias_declaration" | "type_definition" => {
                    if self.declares(parent, key)? {
                        return None;
                    }
                }
                "field_expression"
                | "argument_list"
                | "call_expression"
                | "return_statement"
                | "expression_statement"
                | "parenthesized_expression"
                | "binary_expression"
                | "type_descriptor"
                | "parameter_declaration"
                | "optional_parameter_declaration"
                | "parameter_list"
                | "function_declarator"
                | "template_function"
                | "template_argument_list" => {}
                // A control initializer, lambda capture or template may bind the same word.
                _ => return None,
            }
            at = parent;
        }
        None
    }

    fn declares(&mut self, declaration: Node<'_>, key: &str) -> Option<bool> {
        if declaration.kind() == "alias_declaration" {
            return Some(text(declaration.child_by_field_name("name")?, self.source) == key);
        }
        let mut cursor = declaration.walk();
        let mut declarations = declaration.children_by_field_name("declarator", &mut cursor);
        let first = declarations.next()?;
        if declarations.next().is_some() {
            return None;
        }
        Some(text(name(first)?, self.source) == key)
    }
}
