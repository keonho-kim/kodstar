// Purpose: Derive routes, layout ancestry and loader dependencies from framework file conventions.
// Pattern: Streaming file adapter.
// Usage: The extraction dispatcher supplies existing definitions without parsing a file twice.
// Related: crates/kodstar-core/src/application/analysis/extraction.rs, crates/kodstar-core/src/domain/semantic.rs.

use crate::{
    Language, Result,
    domain::{facts::Fact, semantic::Space, source::SourceSpan, symbols::SymbolKind, web},
};
use std::path::Path;

#[derive(Clone, Copy, PartialEq)]
enum Role {
    Page,
    Layout,
    Endpoint,
    PagesApi,
    Loader,
    LayoutLoader,
}

pub(super) struct File {
    role: Role,
    directory: String,
    path: String,
    kit: bool,
    server: bool,
    root: String,
    targets: Vec<(String, u32, SourceSpan)>,
    file: Option<SourceSpan>,
}

impl File {
    pub fn identify(language: Language, path: &Path) -> Option<Self> {
        if !matches!(
            language,
            Language::TypeScript
                | Language::JavaScript
                | Language::Astro
                | Language::Svelte
                | Language::Vue
        ) {
            return None;
        }
        let parent = path.parent()?.to_str()?;
        let stem = path.file_stem()?.to_str()?;
        if parent.len() > 2048 || parent.is_empty() {
            return None;
        }
        let mut dir = path.parent()?;
        let (base, role, kit, include_name) = loop {
            let key = dir.file_name()?.to_str()?;
            let route = match key {
                "app" if matches!(language, Language::JavaScript | Language::TypeScript) => {
                    match stem {
                        "page" => Role::Page,
                        "layout" => Role::Layout,
                        "route" => Role::Endpoint,
                        _ => return None,
                    }
                }
                "routes" => match stem {
                    "+server" => Role::Endpoint,
                    "+page" if language == Language::Svelte => Role::Page,
                    "+layout" if language == Language::Svelte => Role::Layout,
                    "+page" | "+page.server" => Role::Loader,
                    "+layout" | "+layout.server" => Role::LayoutLoader,
                    _ => return None,
                },
                "pages" if !stem.starts_with('_') && !stem.contains('.') => {
                    if path.strip_prefix(dir).ok()?.starts_with("api")
                        && matches!(language, Language::JavaScript | Language::TypeScript)
                    {
                        Role::PagesApi
                    } else {
                        Role::Page
                    }
                }
                _ => {
                    dir = dir.parent()?;
                    continue;
                }
            };
            break (dir, route, key == "routes", key == "pages");
        };
        let mut parts = Vec::new();
        for part in path
            .parent()?
            .strip_prefix(base)
            .ok()?
            .iter()
            .map(|s| s.to_str())
            .chain((include_name && stem != "index").then_some(Some(stem)))
        {
            let s = part?;
            if s.starts_with('(') && s.ends_with(')') {
                continue;
            }
            if s.starts_with(['_', '@', '(']) || s.contains('=') {
                return None;
            }
            parts.push(if s.starts_with("[[...") && s.ends_with("]]") {
                "*".into()
            } else if s.starts_with("[...") && s.ends_with(']') {
                if language == Language::Astro {
                    "*".into()
                } else {
                    "**".into()
                }
            } else if let Some(name) = s.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
                format!(":{name}")
            } else {
                s.to_owned()
            });
        }
        if parts.len() > 128 {
            return None;
        }
        let route = format!("/{}", parts.join("/"));
        web::pattern(&route)?;
        Some(Self {
            role,
            kit,
            server: stem.ends_with(".server"),
            directory: parent.into(),
            root: base.to_str()?.into(),
            path: route,
            targets: Vec::new(),
            file: None,
        })
    }
    pub fn observe(&mut self, fact: &Fact, source: &[u8]) {
        let Fact::Definition(d) = fact else {
            return;
        };
        if d.local_id == 0 {
            self.file = Some(d.span);
            return;
        }
        if d.owner != Some(0)
            || self.targets.len() > 32
            || !matches!(d.kind, SymbolKind::Function | SymbolKind::Class)
        {
            return;
        }
        let start = d.span.start_byte.min(source.len());
        let prefix = &source[start.saturating_sub(100)..start];
        let is_default = prefix.trim_ascii_end().ends_with(b"export default");
        match self.role {
            Role::Endpoint | Role::PagesApi | Role::Page
                if d.exported && web::method(&d.name) == Some(d.name.as_str()) =>
            {
                self.targets.push((d.name.clone(), d.local_id, d.span));
            }
            Role::Loader if self.server && d.name == "actions.default" => {
                self.targets.push(("POST".into(), d.local_id, d.span));
            }
            Role::LayoutLoader | Role::Loader if d.name == "load" && d.exported => {
                self.targets.push(("load".into(), d.local_id, d.span));
            }
            Role::Page | Role::Layout | Role::PagesApi if is_default => {
                self.targets.push((
                    if self.role == Role::PagesApi {
                        "ALL"
                    } else {
                        "GET"
                    }
                    .into(),
                    d.local_id,
                    d.span,
                ));
            }
            _ => {}
        }
    }
    pub fn finish(mut self, emit: &mut dyn FnMut(Fact) -> Result<()>) -> Result<()> {
        let Some(span) = self.file else {
            return Ok(());
        };
        if self.targets.is_empty() && matches!(self.role, Role::Page | Role::Layout) {
            self.targets.push(("GET".into(), 0, span));
        }
        for (method, id, span) in self.targets {
            let dir = Path::new(&self.directory);
            match self.role {
                Role::Loader if method == "POST" => {
                    emit(
                        Space::Handler
                            .key(format!("POST {}", self.path))
                            .provider(id, span),
                    )?;
                    continue;
                }
                Role::Loader | Role::LayoutLoader => {
                    let slot = if self.role == Role::Loader {
                        "page"
                    } else {
                        "layout"
                    };
                    let side = if self.server { "server" } else { "universal" };
                    emit(
                        Space::Load
                            .key(format!("{slot}:{side}:{}", self.directory))
                            .provider(id, span),
                    )?;
                    continue;
                }
                Role::Layout => emit(Space::Layout.key(&self.directory).provider(id, span))?,
                _ => emit(
                    Space::Handler
                        .key(format!("{method} {}", self.path))
                        .provider(id, span),
                )?,
            }
            if matches!(self.role, Role::Page | Role::Layout) {
                if self.kit {
                    let slot = if self.role == Role::Page {
                        "page"
                    } else {
                        "layout"
                    };
                    for side in ["server", "universal"] {
                        emit(
                            Space::Load
                                .key(format!("{slot}:{side}:{}", self.directory))
                                .usage(id, 0, span, None),
                        )?;
                    }
                }
                for parent in dir.ancestors().skip(usize::from(self.role == Role::Layout)) {
                    if !parent.starts_with(&self.root) {
                        break;
                    }
                    emit(
                        Space::Layout
                            .key(parent.to_string_lossy())
                            .usage(id, 0, span, None),
                    )?;
                }
            }
        }
        Ok(())
    }
}
