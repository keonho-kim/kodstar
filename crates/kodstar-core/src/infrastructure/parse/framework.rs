// Purpose: Lower framework syntax to shared semantic identities and registration sites.
// Pattern: Syntax adapter boundary.
// Usage: One adapter state belongs to each parser walk and borrows only the current source.
// Related: crates/kodstar-core/src/domain/semantic.rs, crates/kodstar-core/src/infrastructure/parse/walk.rs.

mod annotations;
mod profile;
mod routes;
mod ui;
use super::{Extractor, span};
use crate::{
    Error, Result,
    domain::{
        facts::{Binding, Fact, SyntaxUse},
        relations::RelationKind,
        web::Route,
    },
};
pub(super) use profile::Profile;
use tree_sitter::Node;

impl Extractor<'_> {
    pub(super) fn route_registration(
        &mut self,
        route: Route,
        target: Option<u32>,
        scope: u32,
        source: u32,
        node: Node<'_>,
    ) -> Result<()> {
        let expression = format!("{} {}", route.method, route.path);
        let data = serde_json::to_string(&route)
            .map_err(|e| Error::caused_by("encode endpoint declaration", e))?;
        if data.len() > self.fact_limit {
            return Err(Error::new(
                crate::ErrorKind::Limit,
                "endpoint exceeds fact budget",
            ));
        }
        if route.last
            && route.app.is_some()
            && self.framework.packages.contains("@hono")
            && let Some(args) = node.parent().filter(|n| n.kind() == "arguments")
        {
            // The registered handler consumes the validator's schema. Keep
            // its registration position for the same-origin check at link time.
            for middleware in args
                .named_children(&mut args.walk())
                .take_while(|n| n.start_byte() < node.start_byte())
            {
                if let Some(callee) = middleware.child_by_field_name("function")
                    && self
                        .framework
                        .imports
                        .get(super::text(callee, self.source))
                        .is_some_and(|(lib, name)| {
                            lib == "@hono"
                                && matches!(
                                    name.as_str(),
                                    "zValidator" | "vValidator" | "sValidator"
                                )
                        })
                    && let Some(schema) = middleware
                        .child_by_field_name("arguments")
                        .and_then(|v| v.named_child(1))
                        .filter(|n| n.kind() == "identifier")
                {
                    (self.emit)(Fact::Use(SyntaxUse {
                        source,
                        scope,
                        expression: format!("@validator:{}", super::text(schema, self.source)),
                        relation: RelationKind::DependsOn,
                        span: span(node),
                        condition: None,
                        type_only: false,
                    }))?;
                }
            }
        }
        (self.emit)(Fact::Binding(Binding {
            name: "@route".into(),
            kind: "http_route",
            target,
            scope,
            module: Some(data),
            imported_name: None,
            type_name: None,
            span: span(node),
        }))?;
        (self.emit)(Fact::Use(SyntaxUse {
            source,
            scope,
            expression,
            relation: RelationKind::Handles,
            span: span(node),
            condition: None,
            type_only: false,
        }))
    }
}

impl Extractor<'_> {
    pub(super) fn framework_syntax(
        &mut self,
        n: Node<'_>,
        kind: &str,
        ctx: &super::Context,
    ) -> Result<()> {
        use crate::Language::*;
        if matches!(self.language, JavaScript | TypeScript) {
            return self.ui_syntax(n, kind, ctx);
        }
        if !matches!(
            kind,
            "call"
                | "call_expression"
                | "invocation_expression"
                | "scoped_call_expression"
                | "list_lit"
                | "tuple"
        ) {
            return Ok(());
        }
        if let Some(site) = routes::registration(self, n) {
            let routes::Site {
                method,
                path,
                target,
                name,
            } = site;
            if let Some(name) = name {
                self.route_registration(
                    Route {
                        app: None,
                        method: method.into(),
                        path,
                        handler: Some(name),
                        last: true,
                    },
                    None,
                    ctx.scope,
                    ctx.source,
                    target,
                )?;
            } else {
                self.endpoint(ctx.source, method, &path, target)?;
            }
        }
        Ok(())
    }

    fn endpoint(&mut self, owner: u32, method: &str, path: &str, site: Node<'_>) -> Result<()> {
        if crate::domain::web::pattern(path).is_some() {
            let fact = crate::domain::semantic::Space::Handler
                .key(format!("{method} {path}"))
                .provider(owner, span(site));
            (self.emit)(fact)?;
        }
        Ok(())
    }

    pub(super) fn framework_declaration(
        &mut self,
        node: Node<'_>,
        ctx: &super::Context,
        parent: u32,
        scope: u32,
    ) -> Result<()> {
        if matches!(
            self.language,
            crate::Language::JavaScript | crate::Language::TypeScript
        ) {
            self.ui_declaration(node, ctx, parent, scope)?;
        } else {
            self.endpoint_annotations(node, ctx)?;
        }
        Ok(())
    }
}
