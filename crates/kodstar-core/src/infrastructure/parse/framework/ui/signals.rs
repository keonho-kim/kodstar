// Purpose: Lower reactive inputs, setters, projections and validation schemas to addressable values.
// Pattern: Local def-use graph.
// Usage: The component walker passes a declarator in its enclosing lexical context.
// Related: crates/kodstar-core/src/infrastructure/parse/framework/ui.rs, crates/kodstar-core/src/infrastructure/parse/bindings.rs.

use super::{Context, Edge, Extractor, Fact, Node, Result, Slot, hook, semantic, span, text};
use crate::domain::{
    facts::{Binding, Definition},
    symbols::SymbolKind,
};

impl Extractor<'_> {
    pub(super) fn signals(&mut self, n: Node<'_>, ctx: &Context) -> Result<()> {
        let Some((name, call)) = n
            .child_by_field_name("name")
            .zip(n.child_by_field_name("value"))
        else {
            return Ok(());
        };
        let Some(callee) = call.child_by_field_name("function") else {
            return Ok(());
        };
        let raw = text(callee, self.source);
        let head = raw.split('.').next().unwrap_or(raw);
        let api = if self
            .framework
            .imports
            .get(head)
            .is_some_and(|(fam, _)| matches!(fam.as_str(), "zod" | "valibot"))
            && matches!(
                raw.rsplit('.').next(),
                Some("object" | "strictObject" | "union" | "array")
            ) {
            "schema"
        } else if let Some(key) = hook(&self.framework, raw) {
            key
        } else {
            return Ok(());
        };
        let consumes_context = api == "useContext";
        let category = match api {
            "useState" | "useReducer" | "useRef" | "ref" | "reactive" | "shallowRef" | "signal"
            | "createSignal" | "writable" | "readable" | "$state" | "$state.raw" => "state",
            "useMemo" | "useCallback" | "computed" | "createMemo" | "derived" | "$derived"
            | "$derived.by" => "derived",
            "createContext" | "useContext" => "context",
            "schema" => "schema",
            _ => return Ok(()),
        };
        let Some(first) = (if name.kind() == "array_pattern" {
            name.named_child(0)
        } else {
            Some(name)
        }) else {
            return Ok(());
        };
        if first.kind() != "identifier" {
            return Ok(());
        }
        let source = self.source;
        let Some(id) = self.signal(first, ctx, category)? else {
            return Ok(());
        };
        if consumes_context
            && let Some(param) = call
                .child_by_field_name("arguments")
                .and_then(|args| args.named_child(0))
            && param.kind() == "identifier"
            && self
                .framework
                .ui
                .get(param, text(param, source), source)
                .is_none()
        {
            let mut owner = ctx.clone();
            owner.source = id;
            self.usage(
                &owner,
                self.reference_text(param)?,
                Edge::DependsOn,
                span(param),
            )?;
        }
        if category == "context" {
            (self.emit)(semantic::local(
                ctx.source,
                ctx.scope,
                id,
                Edge::DependsOn,
                span(first),
            ))?;
        }
        if name.kind() == "array_pattern"
            && let Some(setter) = name.named_child(1).filter(|s| s.kind() == "identifier")
            && let Some(writer) = self.signal(setter, ctx, "setter")?
        {
            (self.emit)(semantic::local(
                writer,
                ctx.scope,
                id,
                Edge::DependsOn,
                span(setter),
            ))?;
        }
        if let Some(args) = call.child_by_field_name("arguments") {
            let mut cursor = args.walk();
            let mut count = 0;
            loop {
                count += 1;
                if count % 256 == 0 {
                    self.cancel.check()?;
                }
                if count > self.fact_limit / 8 {
                    return Err(crate::Error::new(
                        crate::ErrorKind::Limit,
                        "reactive expression exceeds fact budget",
                    ));
                }
                let term = cursor.node();
                if term.kind() == "identifier"
                    && let Some(input) = self.framework.ui.get(term, text(term, source), source)
                    && input != id
                {
                    (self.emit)(semantic::local(
                        id,
                        ctx.scope,
                        input,
                        Edge::DependsOn,
                        span(term),
                    ))?;
                }
                if cursor.goto_first_child() {
                    continue;
                }
                while !cursor.goto_next_sibling() {
                    if !cursor.goto_parent() {
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    }

    fn signal(&mut self, n: Node<'_>, ctx: &Context, role: &str) -> Result<Option<u32>> {
        let name = text(n, self.source);
        if name.len() > 256 {
            return Ok(None);
        }
        if self.framework.ui.count >= self.fact_limit / 256 {
            return Err(crate::Error::new(
                crate::ErrorKind::Limit,
                "too many local state cells",
            ));
        }
        let mut block = n;
        while let Some(p) = block.parent() {
            block = p;
            if matches!(block.kind(), "statement_block" | "program") {
                break;
            }
        }
        let id = self.allocate()?;
        let qualified_name = ctx.prefix.child(name, self.fact_limit)?.render()?;
        (self.emit)(Fact::Definition(Definition {
            local_id: id,
            owner: Some(ctx.source),
            scope: ctx.scope,
            name: name.into(),
            qualified_name,
            kind: SymbolKind::Field,
            signature: role.into(),
            condition: ctx.condition.as_deref().map(str::to_owned),
            span: span(n),
            exported: ctx.scope == 0 && super::super::super::javascript::imports::exported(n),
        }))?;
        (self.emit)(Fact::Binding(Binding {
            scope: ctx.scope,
            name: name.into(),
            target: Some(id),
            module: None,
            imported_name: None,
            type_name: None,
            kind: "value",
            span: span(n),
        }))?;
        let ui = &mut self.framework.ui;
        ui.count += 1;
        ui.vars.entry(name.into()).or_default().push(Slot {
            start: n.end_byte(),
            end: block.end_byte(),
            id,
        });
        Ok(Some(id))
    }
}
