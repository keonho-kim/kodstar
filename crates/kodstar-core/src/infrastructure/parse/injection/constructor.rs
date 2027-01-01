// Purpose: Match explicit constructor assignments to registered service types.
// Pattern: Structural binding extraction.
// Usage: Injection slots and .NET service registration calls share this adapter.
// Related: crates/kodstar-core/src/infrastructure/parse/injection.rs, crates/kodstar-core/src/infrastructure/parse/contracts.rs.

use super::{BTreeMap, Context, Extractor, Provider, Result, span, text};
use tree_sitter::Node;

pub(super) fn bindings(body: Node<'_>, src: &[u8], fields: &mut BTreeMap<String, String>) {
    let mut cursor = body.walk();
    let mut constructors = body
        .named_children(&mut cursor)
        .filter(|n| n.kind() == "constructor_declaration");
    let Some(ctor) = constructors.next() else {
        return;
    };
    if constructors.next().is_some() {
        return;
    }
    let Some((params, block)) = ctor
        .child_by_field_name("parameters")
        .zip(ctor.child_by_field_name("body"))
    else {
        return;
    };
    let mut types = BTreeMap::new();
    for param in params.named_children(&mut params.walk()) {
        if let Some((name, ty)) = param
            .child_by_field_name("name")
            .zip(param.child_by_field_name("type"))
            && matches!(ty.kind(), "identifier" | "type_identifier")
        {
            let qualifier = param
                .named_child(0)
                .filter(|m| m.kind() == "modifiers")
                .and_then(|m| {
                    m.named_children(&mut m.walk()).find_map(|item| {
                        let (ann, args) = super::annotation(item, src);
                        if !matches!(ann, "Qualifier" | "Named") {
                            return None;
                        }
                        super::token(args?.named_child(0)?, src)
                    })
                });
            types.insert(
                text(name, src),
                qualifier.unwrap_or_else(|| text(ty, src).to_owned()),
            );
        }
    }
    for stmt in block.named_children(&mut block.walk()) {
        let Some(assign) = stmt
            .named_child(0)
            .filter(|n| n.kind() == "assignment_expression")
        else {
            continue;
        };
        let Some((left, right)) = assign
            .child_by_field_name("left")
            .zip(assign.child_by_field_name("right"))
        else {
            continue;
        };
        if src[left.end_byte()..right.start_byte()].trim_ascii() != b"=" {
            continue;
        }
        let raw = text(left, src);
        let field = if let Some(name) = raw.strip_prefix("this.") {
            name
        } else if left.kind() == "identifier" && !types.contains_key(raw) {
            raw
        } else {
            continue;
        };
        if field.contains('.') || field.len() > 256 {
            continue;
        }
        if let Some(key) = types.get(text(right, src)) {
            fields.insert(field.to_owned(), key.clone());
        } else {
            fields.remove(field);
        }
    }
}

impl Extractor<'_> {
    pub(in crate::infrastructure::parse) fn service_registration(
        &mut self,
        callee: Node<'_>,
        context: &Context,
    ) -> Result<()> {
        let Some(name) = callee
            .child_by_field_name("name")
            .filter(|n| n.kind() == "generic_name")
        else {
            return Ok(());
        };
        let Some(method) = name.named_child(0) else {
            return Ok(());
        };
        if !matches!(
            text(method, self.source),
            "AddScoped" | "AddTransient" | "AddSingleton"
        ) {
            return Ok(());
        }
        let Some(args) = name
            .named_child(1)
            .filter(|n| n.kind() == "type_argument_list" && n.named_child_count() == 2)
        else {
            return Ok(());
        };
        let Some((key, ty)) = args.named_child(0).zip(args.named_child(1)) else {
            return Ok(());
        };
        if key.kind() != "identifier" || ty.kind() != "identifier" || args.byte_range().len() > 512
        {
            return Ok(());
        }
        (self.emit)(Provider::Class(text(ty, self.source)).registration(
            text(key, self.source),
            context.source,
            span(callee),
        ))
    }
}
