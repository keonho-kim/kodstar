// Purpose: Bind framework adapters to imports, aliases, constructors and embedded formats.
// Pattern: File-local evidence collection.
// Usage: Each syntax tree supplies its profile once before walking individual sites.
// Related: crates/kodstar-core/src/infrastructure/parse/framework.rs, crates/kodstar-core/src/infrastructure/parse/walk.rs.

use super::super::{literals, text};
use crate::{Cancellation, Language, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use tree_sitter::Node;

#[derive(Default)]
pub(in crate::infrastructure::parse) struct Profile {
    pub enabled: bool,
    pub packages: BTreeSet<String>,
    pub imports: BTreeMap<String, (String, String)>,
    pub routers: BTreeMap<String, String>,
    pub clients: BTreeMap<String, String>,
    pub component: bool,
    pub reactive: bool,
    pub server: bool,
    pub page_actions: bool,
    pub(super) ui: super::ui::Bindings,
}

impl Profile {
    pub(in crate::infrastructure::parse) fn identify(
        lang: Language,
        root: Node<'_>,
        src: &[u8],
        path: &Path,
        cancel: &Cancellation,
    ) -> Result<Self> {
        use Language::*;
        let mut state = Self::default();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default();
        let has = |needle: &[u8]| memchr::memmem::find(src, needle).is_some();
        let js = matches!(lang, JavaScript | TypeScript);
        state.page_actions = js && path.file_stem().is_some_and(|n| n == "+page.server");
        state.component = js && matches!(ext, "vue" | "svelte" | "astro" | "jsx" | "tsx");
        let inspect = match lang {
            Python => has(b"import"),
            JavaScript | TypeScript => {
                state.component
                    || state.page_actions
                    || has(b"import")
                    || has(b"require(")
                    || has(b"use server")
                    || has(b"use client")
            }
            Rust => has(b"axum") || has(b"actix_web") || has(b"rocket"),
            C | Cpp => has(b"evhttp_set_cb") || has(b"httplib") || has(b"crow.h"),
            Go => has(b"import"),
            Php => has(b"Route") || has(b"Laravel"),
            Swift => has(b"Vapor"),
            Kotlin | Scala => has(b"Mapping") || has(b"ktor") || has(b"cask"),
            CSharp => has(b"Map") || has(b"Http") || has(b"Route"),
            Ruby => has(b"sinatra") || has(b"Rails.application"),
            Zig => has(b"httpz") || has(b"http.zig"),
            CommonLisp => has(b"hunchentoot") || has(b"HUNCHENTOOT"),
            Erlang => has(b"cowboy_router"),
            Elixir => has(b"Phoenix.Router"),
            _ => false,
        };
        if !inspect {
            return Ok(state);
        }
        if js || lang == Python {
            let mut prologue = js;
            for item in root.named_children(&mut root.walk()) {
                cancel.check()?;
                if item.is_extra() {
                    continue;
                }
                if prologue
                    && item.kind() == "expression_statement"
                    && let Some(value) = item.named_child(0).and_then(|n| literals::string(n, src))
                {
                    if value == "use server" {
                        state.server = true;
                    }
                    if value == "use client" {
                        state.component = true;
                    }
                }
                if item.kind() != "expression_statement"
                    || !item.named_child(0).is_some_and(|n| n.kind() == "string")
                {
                    prologue = false;
                }
                if item.kind() == "import_statement" && js {
                    let Some(module) = item
                        .child_by_field_name("source")
                        .and_then(|n| literals::string(n, src))
                    else {
                        continue;
                    };
                    if module.len() > 256 || text(item, src).starts_with("import type ") {
                        continue;
                    }
                    let family = module.split('/').next().unwrap_or("");
                    if !matches!(
                        family,
                        "react"
                            | "react-dom"
                            | "preact"
                            | "solid-js"
                            | "vue"
                            | "svelte"
                            | "next"
                            | "@astryxdesign"
                            | "express"
                            | "fastify"
                            | "koa"
                            | "@koa"
                            | "koa-router"
                            | "hono"
                            | "@hono"
                            | "zod"
                            | "valibot"
                            | "@nestjs"
                            | "@angular"
                            | "node:events"
                            | "events"
                    ) {
                        continue;
                    }
                    state.packages.insert(family.into());
                    if let Some(clause) =
                        item.named_child(0).filter(|c| c.kind() == "import_clause")
                    {
                        for spec in clause.named_children(&mut clause.walk()) {
                            match spec.kind() {
                                "identifier" => state.import(text(spec, src), family, "default"),
                                "namespace_import" => {
                                    if let Some(local) = spec.named_child(0) {
                                        state.import(text(local, src), family, "*");
                                    }
                                }
                                "named_imports" => {
                                    for named in spec.named_children(&mut spec.walk()) {
                                        if let Some(orig) = named.child_by_field_name("name")
                                            && !text(named, src).starts_with("type ")
                                        {
                                            let local =
                                                named.child_by_field_name("alias").unwrap_or(orig);
                                            state.import(text(local, src), family, text(orig, src));
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                } else if lang == Python
                    && matches!(item.kind(), "import_from_statement" | "import_statement")
                {
                    let module = item
                        .child_by_field_name("module_name")
                        .or_else(|| item.child_by_field_name("name"));
                    let Some(module) = module else {
                        continue;
                    };
                    let family = text(module, src).split(['.', ' ']).next().unwrap_or("");
                    if !matches!(
                        family,
                        "fastapi" | "flask" | "django" | "starlette" | "litestar"
                    ) {
                        continue;
                    }
                    state.packages.insert(family.to_owned());
                    for n in item.children_by_field_name("name", &mut item.walk()) {
                        let name = n.child_by_field_name("name").unwrap_or(n);
                        let local = n.child_by_field_name("alias").unwrap_or(name);
                        state.import(text(local, src), family, text(name, src));
                    }
                }
                let decl = item.child_by_field_name("declaration").unwrap_or(item);
                if !matches!(
                    decl.kind(),
                    "lexical_declaration" | "variable_declaration" | "expression_statement"
                ) {
                    continue;
                }
                let Some(init) = decl.named_child(0) else {
                    continue;
                };
                let Some(key) = init
                    .child_by_field_name("left")
                    .or_else(|| init.child_by_field_name("name"))
                    .filter(|n| n.kind() == "identifier")
                else {
                    continue;
                };
                let key = text(key, src);
                let Some(value) = init
                    .child_by_field_name("right")
                    .or_else(|| init.child_by_field_name("value"))
                else {
                    continue;
                };
                let Some(callee) = value
                    .child_by_field_name("function")
                    .or_else(|| value.child_by_field_name("constructor"))
                else {
                    continue;
                };
                let raw = text(callee, src);
                if state
                    .imports
                    .get(raw)
                    .is_some_and(|(pkg, method)| pkg == "hono" && method == "hc")
                    && let Some(url) = value
                        .child_by_field_name("arguments")
                        .and_then(|a| a.named_child(0))
                        .and_then(|v| literals::literal(v, src, 0))
                        .and_then(|s| crate::domain::web::request_path(&s))
                    && key.len() <= 256
                    && state.clients.len() < 256
                {
                    state.clients.insert(key.into(), url);
                }
                if raw == "require"
                    && let Some(module) = value
                        .child_by_field_name("arguments")
                        .and_then(|v| v.named_child(0))
                        .and_then(|v| literals::string(v, src))
                {
                    if matches!(
                        module,
                        "express" | "fastify" | "koa-router" | "@koa/router" | "react"
                    ) {
                        state.import(key, module, "default");
                        state.packages.insert(module.into());
                    }
                    continue;
                }
                let (head, member) = raw.split_once('.').unwrap_or((raw, ""));
                if let Some((package, original)) = state.imports.get(head) {
                    let constructor = if member.is_empty() {
                        original.as_str()
                    } else {
                        member
                    };
                    if matches!(
                        (package.as_str(), constructor),
                        ("fastapi", "FastAPI" | "APIRouter")
                            | ("flask", "Flask" | "Blueprint")
                            | (
                                "express" | "fastify" | "koa-router" | "@koa/router" | "@koa",
                                "default" | "Router" | "Fastify" | "fastify"
                            )
                    ) {
                        let mut prefix = Some(String::new());
                        if let Some(args) = value.child_by_field_name("arguments") {
                            for arg in args.named_children(&mut args.walk()) {
                                if arg.child_by_field_name("name").is_some_and(|k| {
                                    matches!(text(k, src), "prefix" | "url_prefix")
                                }) {
                                    prefix = arg
                                        .child_by_field_name("value")
                                        .and_then(|n| literals::literal(n, src, 0));
                                }
                            }
                        }
                        if let Some(prefix) = prefix
                            && key.len() <= 256
                            && state.routers.len() < 256
                        {
                            state.routers.insert(key.into(), prefix);
                        }
                    }
                }
            }
        } else {
            for item in root.named_children(&mut root.walk()) {
                cancel.check()?;
                if !matches!(
                    item.kind(),
                    "use_declaration"
                        | "import_declaration"
                        | "import"
                        | "preproc_include"
                        | "namespace_use_declaration"
                        | "using_directive"
                        | "variable_declaration"
                        | "call"
                ) {
                    continue;
                }
                let decl = text(item, src);
                for package in [
                    "axum",
                    "actix_web",
                    "rocket",
                    "net/http",
                    "gin-gonic",
                    "labstack/echo",
                    "gofiber",
                    "event2/http.h",
                    "httplib",
                    "Vapor",
                    "cask",
                    "ktor",
                    "springframework",
                    "Illuminate",
                    "sinatra",
                    "httpz",
                    "http.zig",
                    "AspNetCore",
                ] {
                    if decl.contains(package) {
                        state.packages.insert(package.into());
                    }
                }
            }
        }
        state.enabled = state.page_actions
            || state.component
            || state.server
            || !state.packages.is_empty()
            || matches!(lang, Elixir | Erlang | CommonLisp | Rust | CSharp)
            || js && has(b".subscribe(")
            || js && has(b".on(");
        state.reactive = js
            && (matches!(ext, "vue" | "svelte")
                || ["react", "preact", "solid-js", "vue", "svelte", "@angular"]
                    .iter()
                    .any(|p| state.packages.contains(*p)));
        Ok(state)
    }

    fn import(&mut self, local: &str, family: &str, export: &str) {
        if local.len() <= 256 && export.len() <= 256 && self.imports.len() < 512 {
            self.imports
                .insert(local.into(), (family.into(), export.into()));
        }
    }

    pub(in crate::infrastructure::parse) fn router(
        &self,
        name: &str,
        site: Node<'_>,
        src: &[u8],
    ) -> Option<&str> {
        let prefix = self.routers.get(name)?;
        let mut parent = site.parent();
        while let Some(n) = parent {
            if let Some(params) = n
                .child_by_field_name("parameters")
                .or_else(|| n.child_by_field_name("parameter"))
                && text(params, src)
                    .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
                    .any(|s| s == name)
            {
                return None;
            }
            parent = n.parent();
        }
        Some(prefix)
    }
}
