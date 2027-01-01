// Purpose: Extract constructor and field injection slots and their explicit provider bindings.
// Pattern: Declarative framework adapter.
// Usage: Type declarations own the slot map used by calls within their body.
// Related: crates/kodstar-core/src/infrastructure/parse/contracts.rs, crates/kodstar-core/src/application/analysis/resolve/injection.rs.

mod constructor;
use super::{Context, Extractor, contracts::annotation, literals, span, text};
use crate::{
    Language, Result,
    domain::semantic::{Provider, Space},
};
use std::collections::BTreeMap;
use tree_sitter::Node;

pub(super) struct Slots {
    fields: BTreeMap<String, String>,
    language: Language,
}

impl Slots {
    pub(super) fn member(&self, node: Node<'_>, callee: Node<'_>, source: &[u8]) -> Option<String> {
        let (receiver, method) = if self.language == Language::Java {
            (node.child_by_field_name("object")?, callee)
        } else if self.language == Language::CSharp {
            (
                callee.child_by_field_name("expression")?,
                callee.child_by_field_name("name")?,
            )
        } else {
            (
                callee.child_by_field_name("object")?,
                callee.child_by_field_name("property")?,
            )
        };
        let raw = text(receiver, source);
        let field = raw.strip_prefix("this.").or_else(|| {
            matches!(self.language, Language::CSharp | Language::Java).then_some(raw)
        })?;
        let token = self.fields.get(field)?;
        let method = text(method, source);
        if method.len() > 256
            || !method
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$'))
        {
            return None;
        }
        let kind = if raw == field { "implicit" } else { "injected" };
        Some(format!("@{kind}:{field}#{method}#{token}"))
    }
}

fn pair<'a>(object: Node<'a>, key: &str, source: &[u8]) -> Option<Node<'a>> {
    let mut matches = object
        .named_children(&mut object.walk())
        .filter(|item| {
            item.child_by_field_name("key")
                .is_some_and(|n| text(n, source).trim_matches(['\'', '"']) == key)
        })
        .collect::<smallvec::SmallVec<[_; 2]>>();
    if matches.len() != 1 {
        return None;
    }
    matches.pop()?.child_by_field_name("value")
}

pub(super) fn token(node: Node<'_>, src: &[u8]) -> Option<String> {
    literals::literal(node, src, 0)
        .or_else(|| (node.kind() == "identifier").then(|| text(node, src).to_owned()))
        .filter(|v| !v.is_empty() && v.len() <= 256 && !v.contains(['#', '\n', '\r']))
}

impl Extractor<'_> {
    pub(super) fn registrations(&mut self, node: Node<'_>, context: &Context) -> Result<()> {
        for group in ["imports", "controllers", "providers", "exports"] {
            if let Some(array) = pair(node, group, self.source).filter(|v| v.kind() == "array") {
                for entry in array.named_children(&mut array.walk()) {
                    if entry.kind() == "identifier" {
                        self.usage(
                            context,
                            self.reference_text(entry)?,
                            crate::RelationKind::References,
                            span(entry),
                        )?;
                    }
                }
            }
        }
        let Some(list) = pair(node, "providers", self.source) else {
            return Ok(());
        };
        if list.kind() != "array" {
            return Ok(());
        }
        for item in list.named_children(&mut list.walk()) {
            self.cancel.check()?;
            let Some(key) = pair(item, "provide", self.source).and_then(|n| token(n, self.source))
            else {
                continue;
            };
            let provider = if let Some(ty) =
                pair(item, "useClass", self.source).filter(|n| n.kind() == "identifier")
            {
                Provider::Class(text(ty, self.source))
            } else if let Some(alias) =
                pair(item, "useExisting", self.source).and_then(|n| token(n, self.source))
            {
                (self.emit)(Provider::Alias(&alias).registration(
                    &key,
                    context.source,
                    span(item),
                ))?;
                continue;
            } else if let Some(ty) =
                pair(item, "useFactory", self.source).filter(|n| n.kind() == "identifier")
            {
                Provider::Factory(text(ty, self.source))
            } else {
                Provider::Dynamic
            };
            (self.emit)(provider.registration(&key, context.source, span(item)))?;
        }
        Ok(())
    }

    pub(super) fn injection_slots(
        &mut self,
        node: Node<'_>,
        context: &Context,
    ) -> Result<Option<Slots>> {
        let Some(body) = node.child_by_field_name("body") else {
            return Ok(None);
        };
        let bytes = &self.source[body.byte_range()];
        if self.language == Language::TypeScript
            && !bytes.contains(&b'@')
            && memchr::memmem::find(bytes, b"inject").is_none()
        {
            return Ok(None);
        }
        let java = self.language == Language::Java;
        let mut fields = BTreeMap::new();
        if matches!(self.language, Language::Java | Language::CSharp) {
            constructor::bindings(body, self.source, &mut fields);
        }
        for member in body.named_children(&mut body.walk()) {
            let mut entries = smallvec::SmallVec::<[_; 4]>::new();
            if !java
                && member.kind() == "public_field_definition"
                && let Some((name, value)) = member
                    .child_by_field_name("name")
                    .zip(member.child_by_field_name("value"))
                && let Some(key) = inject_key(value, self.source)
            {
                fields.insert(text(name, self.source).to_owned(), key);
            } else if java && member.kind() == "field_declaration" {
                if let (Some(name), Some(mods)) = (
                    member
                        .child_by_field_name("declarator")
                        .and_then(|d| d.child_by_field_name("name")),
                    member.named_child(0).filter(|n| n.kind() == "modifiers"),
                ) {
                    entries.push((name, mods, member.child_by_field_name("type")));
                }
            } else if !java
                && member.kind() == "method_definition"
                && member
                    .child_by_field_name("name")
                    .is_some_and(|n| text(n, self.source) == "constructor")
                && let Some(params) = member.child_by_field_name("parameters")
            {
                for param in params.named_children(&mut params.walk()) {
                    if let Some(name) = param
                        .child_by_field_name("pattern")
                        .or_else(|| param.child_by_field_name("name"))
                        && param
                            .children(&mut param.walk())
                            .any(|n| matches!(n.kind(), "accessibility_modifier" | "readonly"))
                    {
                        entries.push((name, param, None));
                    }
                }
            }
            for (name, attributes, ty) in entries {
                let mut enabled = false;
                let mut key = None;
                for attr in attributes.named_children(&mut attributes.walk()) {
                    if !matches!(
                        attr.kind(),
                        "annotation" | "marker_annotation" | "decorator"
                    ) {
                        continue;
                    }
                    let (kind, args) = annotation(attr, self.source);
                    if !matches!(kind, "Inject" | "Qualifier" | "Autowired" | "Resource") {
                        continue;
                    }
                    enabled = true;
                    if let Some(arg) = args.and_then(|a| a.named_child(0)) {
                        key = token(arg, self.source);
                        if key.is_none() {
                            enabled = false;
                            break;
                        }
                    }
                }
                if !enabled {
                    continue;
                }
                if let Some(key) = key.or_else(|| ty.map(|t| text(t, self.source).to_owned())) {
                    let field = text(name, self.source);
                    if field.len() > 256 || key.len() > 256 {
                        continue;
                    }
                    self.depend(context, Space::Service.key(&key), name)?;
                    fields.insert(field.to_owned(), key);
                }
            }
        }
        Ok((!fields.is_empty()).then_some(Slots {
            fields,
            language: self.language,
        }))
    }
}

pub(super) fn inject_key(node: Node<'_>, source: &[u8]) -> Option<String> {
    if node.kind() != "call_expression"
        || text(node.child_by_field_name("function")?, source) != "inject"
    {
        return None;
    }
    let key = node.child_by_field_name("arguments")?.named_child(0)?;
    token(key, source)
}

impl Extractor<'_> {
    /// Spring can inject a component by a declared interface. Only explicit
    /// component declarations and concrete bean return types supply this rule.
    pub(super) fn java_provider_types(
        &mut self,
        node: Node<'_>,
        context: &Context,
        modifiers: Node<'_>,
    ) -> Result<()> {
        let declared = modifiers.named_children(&mut modifiers.walk()).any(|n| {
            matches!(n.kind(), "annotation" | "marker_annotation")
                && matches!(
                    annotation(n, self.source).0,
                    "Service" | "Repository" | "Component" | "Bean" | "Provides"
                )
        });
        if !declared {
            return Ok(());
        }
        let mut types = smallvec::SmallVec::<[Node<'_>; 4]>::new();
        if let Some(interfaces) = node
            .child_by_field_name("interfaces")
            .and_then(|n| n.named_child(0))
        {
            types.extend(interfaces.named_children(&mut interfaces.walk()));
        }
        if let Some(ty) = node.child_by_field_name("type") {
            types.push(ty);
        }
        if let Some(name) = node
            .child_by_field_name("name")
            .filter(|_| node.kind() == "class_declaration")
        {
            types.push(name);
        }
        for ty in types {
            if !matches!(ty.kind(), "type_identifier" | "identifier") {
                continue;
            }
            let token = text(ty, self.source);
            if token.len() > 256 {
                continue;
            }
            (self.emit)(Space::Service.key(token).provider(context.source, span(ty)))?;
        }
        Ok(())
    }
}
