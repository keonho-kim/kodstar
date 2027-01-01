// Purpose: Connect component properties, lifecycle callbacks, signals and client/server boundaries.
// Pattern: File-local semantic lowering.
// Usage: The ordinary JavaScript and TypeScript AST walk visits hooks and JSX with their real owner.
// Related: crates/kodstar-core/src/infrastructure/parse/framework/profile.rs, crates/kodstar-core/src/domain/semantic.rs.

mod calls;
mod props;
mod signals;
use super::super::{Context, Extractor, literals, span, text};
use crate::{
    Result,
    domain::{
        facts::Fact,
        relations::RelationKind as Edge,
        semantic::{self, Space},
    },
};
use std::collections::BTreeMap;
use tree_sitter::Node;

#[derive(Default)]
pub(super) struct Bindings {
    vars: BTreeMap<String, Vec<Slot>>,
    count: usize,
}
struct Slot {
    start: usize,
    end: usize,
    id: u32,
}

impl Bindings {
    fn get(&self, at: Node<'_>, name: &str, source: &[u8]) -> Option<u32> {
        let options = self.vars.get(name)?;
        let slot = options
            .iter()
            .rev()
            .find(|s| s.start <= at.start_byte() && s.end >= at.end_byte())?;
        let mut parent = at.parent();
        while let Some(n) = parent {
            if n.start_byte() < slot.start {
                break;
            }
            if let Some(params) = n
                .child_by_field_name("parameters")
                .or_else(|| n.child_by_field_name("parameter"))
                && text(params, source)
                    .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
                    .any(|p| p == name)
            {
                return None;
            }
            parent = n.parent();
        }
        (slot.id != 0).then_some(slot.id)
    }
}

fn event(key: &str) -> bool {
    matches!(key, "action" | "formAction" | "ref")
        || key
            .strip_prefix("on")
            .is_some_and(|s| s.starts_with(char::is_uppercase))
}
fn lifecycle(key: &str) -> bool {
    matches!(
        key,
        "useEffect"
            | "useLayoutEffect"
            | "useInsertionEffect"
            | "onMounted"
            | "onUnmounted"
            | "onUpdated"
            | "onMount"
            | "onCleanup"
            | "onDestroy"
            | "afterUpdate"
            | "beforeUpdate"
            | "createEffect"
            | "watchEffect"
            | "$effect"
            | "$effect.pre"
    )
}
fn hook<'a>(profile: &'a super::Profile, raw: &'a str) -> Option<&'a str> {
    if !profile.reactive {
        return None;
    }
    let (id, field) = raw.split_once('.').unwrap_or((raw, ""));
    if let Some((family, name)) = profile.imports.get(id) {
        if !matches!(
            family.as_str(),
            "react" | "preact" | "vue" | "svelte" | "solid-js" | "@angular"
        ) {
            return None;
        }
        return Some(if field.is_empty() { name } else { field });
    }
    if matches!(
        raw,
        "$state" | "$state.raw" | "$derived" | "$derived.by" | "$effect" | "$effect.pre" | "$props"
    ) {
        return Some(raw);
    }
    None
}

impl Extractor<'_> {
    pub(super) fn ui_declaration(
        &mut self,
        node: Node<'_>,
        ctx: &Context,
        parent: u32,
        scope: u32,
    ) -> Result<()> {
        if self.framework.server && parent == 0
            || node
                .child_by_field_name("body")
                .and_then(|b| b.named_child(0))
                .filter(|v| v.kind() == "expression_statement")
                .and_then(|v| v.named_child(0))
                .and_then(|n| literals::string(n, self.source))
                == Some("use server")
        {
            (self.emit)(Fact::Binding(crate::domain::facts::Binding {
                scope,
                name: "@action".into(),
                target: Some(ctx.source),
                module: None,
                imported_name: None,
                type_name: None,
                kind: "server_action",
                span: span(node),
            }))?;
        }
        let Some(container) = node.parent() else {
            return Ok(());
        };
        let callback = match container.kind() {
            "arguments" => {
                let Some(callee) = container
                    .parent()
                    .and_then(|p| p.child_by_field_name("function"))
                else {
                    return Ok(());
                };
                hook(&self.framework, text(callee, self.source)).is_some_and(lifecycle)
            }
            "jsx_expression" => container
                .parent()
                .filter(|p| p.kind() == "jsx_attribute")
                .and_then(|a| a.named_child(0))
                .is_some_and(|k| event(text(k, self.source))),
            _ => false,
        };
        if callback {
            if container.kind() == "jsx_expression"
                && let Some(attr) = container.parent()
            {
                self.passed_callback(attr, ctx.source, scope, None)?;
            }
            (self.emit)(semantic::local(
                parent,
                scope,
                ctx.source,
                Edge::EventHandler,
                span(node),
            ))?;
        }
        Ok(())
    }

    pub(super) fn ui_syntax(&mut self, n: Node<'_>, kind: &str, ctx: &Context) -> Result<()> {
        match kind {
            "variable_declarator"
                if self.framework.reactive
                    || self.framework.packages.contains("zod")
                    || self.framework.packages.contains("valibot") =>
            {
                self.signals(n, ctx)?;
                if let Some(name) = n
                    .child_by_field_name("name")
                    .filter(|v| v.kind() == "identifier")
                    && let Some(previous) = self.framework.ui.vars.get_mut(text(name, self.source))
                    && previous.iter().any(|entry| {
                        entry.start < name.start_byte() && entry.end >= name.end_byte()
                    })
                    && previous.last().is_some_and(|v| v.start != name.end_byte())
                {
                    let mut block = n;
                    while let Some(parent) = block.parent() {
                        block = parent;
                        if matches!(block.kind(), "statement_block" | "program") {
                            break;
                        }
                    }
                    if self.framework.ui.count >= self.fact_limit / 256 {
                        return Err(crate::Error::new(
                            crate::ErrorKind::Limit,
                            "too many local state cells",
                        ));
                    }
                    self.framework.ui.count += 1;
                    previous.push(Slot {
                        start: name.end_byte(),
                        end: block.end_byte(),
                        id: 0,
                    });
                }
            }
            "jsx_attribute" => self.property(n, ctx)?,
            "identifier" | "shorthand_property_identifier" if self.framework.ui.count > 0 => {
                let Some(p) = n.parent() else {
                    return Ok(());
                };
                if p.kind() == "array_pattern"
                    || p.child_by_field_name("name") == Some(n)
                    || p.child_by_field_name("key") == Some(n)
                {
                    return Ok(());
                }
                let key = text(n, self.source);
                if let Some(id) = self.framework.ui.get(n, key, self.source)
                    && id != ctx.source
                {
                    // The regular call walker and JSX property adapter already
                    // own these explicit edges, including their original spans.
                    if p.child_by_field_name("function") == Some(n)
                        || p.kind() == "jsx_expression"
                            && p.parent().is_some_and(|n| n.kind() == "jsx_attribute")
                    {
                        return Ok(());
                    }
                    let relation = Edge::DependsOn;
                    (self.emit)(semantic::local(
                        ctx.source,
                        ctx.scope,
                        id,
                        relation,
                        span(n),
                    ))?;
                }
            }
            "call_expression" => self.ui_call(n, ctx)?,
            "string" | "template_string"
                if self.framework.component
                    || self.framework.packages.contains("@astryxdesign") =>
            {
                if n.byte_range().len() <= 4096
                    && text(n, self.source).contains("var(")
                    && let Some(value) = literals::string(n, self.source)
                {
                    let cancel = self.cancel;
                    crate::infrastructure::formats::contracts::css::tokens(
                        value,
                        cancel,
                        |key, _, _, decl| {
                            if decl {
                                Ok(())
                            } else {
                                self.depend(ctx, Space::Token.key(key), n)
                            }
                        },
                    )?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}
impl super::Profile {
    pub(in crate::infrastructure::parse) fn has_signal(&self, name: &str, end: usize) -> bool {
        self.ui
            .vars
            .get(name)
            .and_then(|slots| slots.last())
            .is_some_and(|s| s.start == end && s.id != 0)
    }
}

impl super::Profile {
    /// Keep SvelteKit form action identities stable when the enclosing
    /// module moves. Only exported action declarations establish handlers.
    pub(in crate::infrastructure::parse) fn action_name(
        &self,
        node: Node<'_>,
        source: &[u8],
    ) -> Option<String> {
        if !self.page_actions {
            return None;
        }
        let prop = node.parent().filter(|n| n.kind() == "pair")?;
        let decl = prop
            .parent()?
            .parent()
            .filter(|n| n.kind() == "variable_declarator")?;
        if text(decl.child_by_field_name("name")?, source) != "actions"
            || !super::super::javascript::imports::exported(decl)
        {
            return None;
        }
        let name = prop
            .child_by_field_name("key")
            .filter(|n| n.kind() == "property_identifier")?;
        let key = text(name, source);
        (key.len() <= 256).then(|| format!("actions.{key}"))
    }
}
