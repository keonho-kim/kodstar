// Purpose: Resolve named JavaScript and TypeScript imports across static forwarding modules.
// Pattern: Snapshot-local adjacency index.
// Usage: Module name resolution consults this only for a single, file-scoped provider.
// Related: crates/kodstar-core/src/application/analysis/resolve/modules/exports.rs, crates/kodstar-core/src/application/analysis/resolve/indexed_paths.rs, crates/kodstar-core/src/application/analysis/resolve/prepared.rs.

use super::super::{
    Lookup,
    indexed_paths::{PathKind, normalize},
};
use crate::domain::{diagnostics::Result, resolve::lookup_keys};
use crate::infrastructure::cache::paths::{path_bytes, path_from_bytes};
use rusqlite::params;
use std::{collections::BTreeMap, path::Path, rc::Rc};

#[derive(Default)]
pub(in crate::application::analysis::resolve) struct Index {
    pub remaining: usize,
    files: BTreeMap<i64, Option<Rc<Module>>>,
}

#[derive(Default)]
struct Module {
    direct: BTreeMap<String, Vec<(i64, bool)>>,
    named: BTreeMap<String, Vec<Edge>>,
    stars: Vec<Edge>,
}
struct Edge {
    target: Option<i64>,
    key: Rc<str>,
    imported: Option<String>,
    type_only: bool,
}

// Materialize only the reached modules. Unbounded names, non-file scopes,
// executable exports and unsupported target kinds stay on the general path.
impl Index {
    fn load(&mut self, lookup: &Lookup<'_, '_>, file: i64) -> Result<Option<Rc<Module>>> {
        if let Some(node) = self.files.get(&file) {
            return Ok(node.clone());
        }
        let Some(rest) = self.remaining.checked_sub(384) else {
            return Ok(None);
        };
        self.remaining = rest;
        let node = self.read(lookup, file)?.map(Rc::new);
        self.files.insert(file, node.clone());
        Ok(node)
    }

    fn read(&mut self, lookup: &Lookup<'_, '_>, file: i64) -> Result<Option<Module>> {
        let c = lookup.connection;
        let (path, script): (Vec<u8>, bool) = c.cached_row(
            "SELECT path,language IN ('javascript','typescript') FROM files WHERE id=?1",
            [file],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if !script {
            return Ok(None);
        }
        let path = path_from_bytes(&path)?;
        let parent = path.parent().unwrap_or(Path::new(""));
        let mut module = Module::default();
        let mut declarations=c.cached_prepare(
            "SELECT s.id,s.name,s.kind='field' FROM symbols s CROSS JOIN symbols o ON o.id=s.owner_id
             WHERE s.file_id=?1 AND s.exported=1 AND o.kind='file'")?;
        let mut rows = declarations.query([file])?;
        while let Some(r) = rows.next()? {
            let name: &str = r.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
            let Some(rest) = self.remaining.checked_sub(256 + name.len()) else {
                return Ok(None);
            };
            self.remaining = rest;
            module
                .direct
                .entry(name.into())
                .or_default()
                .push((r.get(0)?, r.get(2)?));
        }
        let mut exports = c.cached_prepare(
            "SELECT b.scope_id,b.module_name,b.imported_name,b.kind,b.name,b.type_name
             FROM resolution_exports e CROSS JOIN bindings b ON b.id=e.binding_id
             WHERE e.file_id=?1 ORDER BY b.id",
        )?;
        let mut rows = exports.query([file])?;
        while let Some(r) = rows.next()? {
            let kind: String = r.get(3)?;
            if r.get::<_, u32>(0)? != 0
                || !matches!(kind.as_str(), "export" | "export_type")
                || !matches!(r.get_ref(5)?, rusqlite::types::ValueRef::Null)
            {
                return Ok(None);
            }
            let Some(raw) = r.get::<_, Option<String>>(1)? else {
                return Ok(None);
            };
            let name: String = r.get(4)?;
            let imported: Option<String> = r.get(2)?;
            let Some(rest) = self
                .remaining
                .checked_sub(672 + name.len() + imported.as_ref().map_or(0, String::len))
            else {
                return Ok(None);
            };
            self.remaining = rest;
            let Some(path) = normalize(parent, &raw).filter(|_| raw.starts_with('.')) else {
                return Ok(None);
            };
            let edge = Edge {
                target: lookup.find_path(&path, PathKind::JavaScript)?,
                key: lookup_keys::path_provider(
                    "javascript",
                    &path_bytes(&lookup_keys::javascript_path(&path)),
                )
                .into(),
                imported,
                type_only: kind == "export_type",
            };
            if name == "*" {
                module.stars.push(edge)
            } else {
                module.named.entry(name).or_default().push(edge)
            }
        }
        Ok(Some(module))
    }
}

#[derive(Default)]
struct Answer {
    ids: Vec<i64>,
    observed: Vec<Rc<str>>,
    reason: Option<&'static str>,
    field: bool,
    forwarded: bool,
}

impl Index {
    fn visit(
        &mut self,
        lookup: &Lookup<'_, '_>,
        file: i64,
        name: &str,
        out: &mut Answer,
    ) -> Result<bool> {
        // A state is the incoming name at a module boundary. A named
        // re-export replaces the top symbol, a star leaves it unchanged.
        // Visiting a file under a different alias is a distinct obligation.
        let mut paths = super::super::paths::Paths::default();
        if !paths.push(file, 0, 0, name) {
            return Ok(false);
        }
        while let Some(super::super::paths::Frame { file, symbol, .. }) = paths.next() {
            if symbol == "default" || symbol == "*" || symbol.contains("::") {
                return Ok(false);
            }
            let Some(module) = self.load(lookup, file)? else {
                return Ok(false);
            };
            if let Some(ids) = module.direct.get(symbol.as_str()) {
                if out.ids.len() + ids.len() > 1024 {
                    return Ok(false);
                }
                for &(id, field) in ids {
                    out.ids.push(id);
                    if field && lookup.relation == "calls" {
                        out.field = true;
                        out.reason = Some(
                            "exported member value is known, its runtime callable is not established",
                        );
                    }
                }
                continue;
            }
            out.forwarded = true;
            let named = module.named.get(symbol.as_str());
            let edges = named.unwrap_or(&module.stars);
            for edge in edges {
                if edge.type_only
                    && !lookup.receiver
                    && matches!(lookup.relation, "calls" | "references" | "indirect_call")
                {
                    out.reason = Some("type-only export cannot establish a runtime value");
                    continue;
                }
                let Some(id) = edge.target else {
                    return Ok(false);
                };
                let next = if named.is_some() {
                    let Some(imported) = edge.imported.as_deref() else {
                        return Ok(false);
                    };
                    imported
                } else {
                    &symbol
                };
                if out.observed.len() >= 2048 {
                    return Ok(false);
                }
                out.observed.push(edge.key.clone());
                if !paths.push(id, 0, 0, next) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

impl Lookup<'_, '_> {
    pub(in crate::application::analysis::resolve) fn script_export(
        &mut self,
        name: &str,
        depth: usize,
    ) -> Result<bool> {
        let file:Option<i64>=self.connection.cached_row(
            "SELECT CASE WHEN count(*)=1 AND NOT EXISTS(SELECT 1 FROM resolution_module_owners WHERE depth=?1)
              THEN min(id) END FROM resolution_modules WHERE depth=?1",[depth],|r|r.get(0))?;
        let Some(file) = file else { return Ok(false) };
        let mut answer = Answer::default();
        if !self
            .prepared
            .script_modules
            .borrow_mut()
            .visit(self, file, name, &mut answer)?
        {
            return Ok(false);
        }
        // A failed proof has no side effects. On success, even edges with
        // no matching export must invalidate the original fact on a later edit.
        for key in answer.observed {
            self.dependency("path_provider", &key, true)?;
        }
        for id in answer.ids {
            self.connection.cached_execute(
                "INSERT OR IGNORE INTO resolution_candidates VALUES(?1)",
                params![id],
            )?;
        }
        if answer.forwarded {
            self.rule = "explicit_module_export";
        }
        self.candidate_only |= answer.field;
        if answer.reason.is_some() {
            self.reason = answer.reason;
        }
        Ok(true)
    }
}
