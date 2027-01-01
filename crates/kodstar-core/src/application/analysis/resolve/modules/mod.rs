// Purpose: 명시적 import·module·재수출 대상 해석.
// Pattern: Simple Module.
// Usage: Lookup의 lexical·import 해석이 호출.
// Related: crates/kodstar-core/src/application/analysis/resolve/mod.rs, crates/kodstar-core/src/application/analysis/resolve/lexical.rs.

pub(super) mod export_records;
pub(super) mod exports;
mod files;
pub(super) mod jvm;
mod named;
pub(super) mod paths;
pub(super) mod scopes;

use crate::application::analysis::resolve::{FileContext, Lookup, rust::index::ModuleSearch};
use crate::domain::diagnostics::Result;
use crate::domain::languages::Language;

pub(in crate::application::analysis::resolve) enum Location {
    Unmapped,
    Project,
    External(String),
}

impl Lookup<'_, '_> {
    pub(in crate::application::analysis::resolve) fn module(
        &mut self,
        context: &FileContext,
        scope: u32,
        module: &str,
        imported: Option<&str>,
        depth: usize,
    ) -> Result<()> {
        self.module_mode(context, scope, module, imported, depth, false)
    }

    pub(in crate::application::analysis::resolve) fn module_mode(
        &mut self,
        context: &FileContext,
        scope: u32,
        module: &str,
        imported: Option<&str>,
        depth: usize,
        python_star: bool,
    ) -> Result<()> {
        if context.language == Language::CSharp
            && self.language == Language::CSharp
            && !python_star
            && self.csharp_import(context, module, imported, depth)?
        {
            return Ok(());
        }
        let frame = self.external_scope()?;
        self.module_inner(context, scope, module, imported, depth, python_star)?;
        self.finish_external_scope(frame, true)
    }

    fn module_inner(
        &mut self,
        context: &FileContext,
        scope: u32,
        module: &str,
        imported: Option<&str>,
        depth: usize,
        python_star: bool,
    ) -> Result<()> {
        if depth >= 32 {
            self.reason = Some("alias or reexport cycle/depth limit");
            return Ok(());
        }
        let saved = self.save_candidates()?;
        self.module_targets(context, scope, module, imported, depth, python_star)?;
        let first_rule = self.rule;
        let mut chain = std::collections::HashSet::new();
        let mut budget = 512 * 1024usize;
        while let Some(next) = self.jump.take() {
            if chain.contains(&next) {
                self.reason = Some("cycle in forwarded module bindings");
                break;
            }
            let Some(left) = budget.checked_sub(160 + next.module.len() + next.imported.len())
            else {
                self.reason = Some("module proof exceeds the analysis budget");
                break;
            };
            budget = left;
            let loaded;
            let target = if let Some(work) = &self.ram {
                work.catalog.context(next.file)?
            } else {
                let Some(value) =
                    super::context(self.connection, next.file, Some(context.language))?
                else {
                    break;
                };
                loaded = value;
                &loaded
            };
            self.module_targets(
                target,
                next.scope,
                &next.module,
                Some(&next.imported),
                depth,
                false,
            )?;
            chain.insert(next);
        }
        if !chain.is_empty() && self.rule != "language_builtin" {
            self.rule = first_rule;
        }
        self.restore_candidates(saved)?;
        Ok(())
    }

    fn module_targets(
        &mut self,
        context: &FileContext,
        scope: u32,
        module: &str,
        imported: Option<&str>,
        depth: usize,
        python_star: bool,
    ) -> Result<()> {
        if matches!(context.language, Language::C | Language::Cpp)
            && module.starts_with("@include:")
            && self.cxx_include(context, scope, module, imported)?
        {
            return Ok(());
        }
        let (location, found, normalized) =
            match self.indexed_module(context, scope, module, imported, depth)? {
                ModuleSearch::Resolved => return Ok(()),
                ModuleSearch::MissingProvider(path) => (Location::Unmapped, false, Some(path)),
                ModuleSearch::UseSql => {
                    match self.named_package(context, scope, module, imported, depth)? {
                        named::Named::Complete => return Ok(()),
                        named::Named::Missing(location) => (location, false, None),
                        named::Named::Generic => {
                            let location = self.module_files(context, scope, module, depth)?;
                            if self.rust_exported_macro(context, scope, module, imported)? {
                                return Ok(());
                            }
                            let found: bool = self.connection.cached_row(
                                "SELECT EXISTS(SELECT 1 FROM resolution_modules WHERE depth=?1)",
                                [depth],
                                |r| r.get(0),
                            )?;
                            (location, found, None)
                        }
                    }
                }
            };
        if !matches!(
            context.language,
            Language::Go
                | Language::Python
                | Language::Rust
                | Language::JavaScript
                | Language::TypeScript
                | Language::Zig
        ) {
            self.dependency("module", &format!("{}:{module}", context.package), found)?;
        }
        if !found {
            if python_star {
                self.candidate_only = true;
                self.reason = Some("external wildcard module export list is not indexed");
            }
            if context.language == Language::Rust && !matches!(location, Location::Project) {
                let normalized = match normalized {
                    Some(path) => path,
                    None => self.module_path(context, scope, module)?,
                };
                if let Some((parent, owner)) = normalized.rsplit_once("::") {
                    let path = imported
                        .filter(|n| *n != "*")
                        .map_or_else(|| owner.to_owned(), |n| format!("{owner}::{n}"));
                    let previous = self.namespace;
                    if imported.is_none() || imported == Some("*") {
                        self.namespace = crate::domain::resolve::namespaces::Namespace::Types;
                    }
                    let result = self.module(context, scope, parent, Some(&path), depth + 1);
                    self.namespace = previous;
                    result?;
                    let identified = self.has_candidates()?;
                    if identified {
                        return Ok(());
                    }
                }
            }
            if matches!(&location, Location::Project) {
                self.reason
                    .get_or_insert("configured or explicit local module target is not indexed");
                return Ok(());
            }

            let redirect = if let Location::External(target) = location {
                Some(target)
            } else {
                None
            };
            let module = redirect.as_deref().unwrap_or(module);
            if matches!(
                context.language,
                Language::Java
                    | Language::Kotlin
                    | Language::Scala
                    | Language::CSharp
                    | Language::Php
            ) && let Some((parent, owner)) =
                module.rsplit_once(if context.language == Language::Php {
                    '\\'
                } else {
                    '.'
                })
            {
                let qualified = imported
                    .filter(|n| *n != "*")
                    .map_or_else(|| owner.to_owned(), |name| format!("{owner}::{name}"));
                return self.module(context, scope, parent, Some(&qualified), depth + 1);
            }
            if !module.starts_with('.')
                && !matches!(
                    module.split("::").next(),
                    Some("crate" | "self" | "super" | "")
                )
            {
                self.external_target(&format!(
                    "{}:module:{module}{}",
                    context.language.as_str(),
                    imported.map(|name| format!("::{name}")).unwrap_or_default()
                ))?;
                self.reason = Some("external module API is not indexed");
                self.rule = "explicit_external_import";
            } else {
                self.reason = Some("explicit project module was not found");
            }
            return Ok(());
        }
        if python_star {
            self.python_star_files(imported.unwrap_or(""), depth)?;
        }
        if imported.is_none() || imported == Some("*") {
            self.connection.cached_execute(
                "INSERT
                OR IGNORE INTO resolution_candidates
                SELECT s.id
                FROM resolution_modules m
                CROSS JOIN symbols s ON m.id=s.file_id
                WHERE m.depth=?1
                AND (s.id IN (SELECT owner_id
                FROM resolution_module_owners
                WHERE depth=?1)
                OR s.kind='file'
                AND NOT EXISTS(SELECT 1
                FROM resolution_module_owners n
                WHERE n.depth=m.depth
                AND n.file_id=s.file_id))",
                [depth],
            )?;
            return Ok(());
        }
        if matches!(context.language, Language::C | Language::Cpp)
            && module.starts_with("@include:")
        {
            self.cxx_included_modules(depth)?;
        }
        self.module_name(context, imported.unwrap_or(""), depth)
    }
}
