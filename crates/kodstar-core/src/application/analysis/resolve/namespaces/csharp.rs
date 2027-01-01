// Purpose: 프로젝트별 C# namespace와 직접 멤버를 입력 세대 안에서 공유한다.
// Pattern: Immutable Index.
// Usage: 기반 타입과 일반 참조 해석이 같은 소속·참조 가시성을 조회한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/namespaces.rs, crates/kodstar-core/src/application/analysis/resolve/modules/mod.rs.

use super::{FileContext, Lookup};
use crate::application::analysis::resolve::budget::Budget;
use crate::domain::diagnostics::Result;
use rusqlite::Connection;

// The package column of namespace_paths already includes admissible project
// references. Matching by owner keeps unrelated, equally named types apart.
type Entry = (i64, String, i64);
pub(in crate::application::analysis::resolve) struct Index {
    namespaces: Vec<Entry>,
    members: Vec<Entry>,
}

impl Index {
    pub(in crate::application::analysis::resolve) fn load(
        c: &Connection,
        budget: &mut Budget<'_>,
    ) -> Result<Option<Self>> {
        if !c.query_row("SELECT EXISTS(SELECT 1 FROM files_rows WHERE language=(SELECT id FROM atoms WHERE value='csharp'))",[],|r| r.get::<_,bool>(0))? {return Ok(None)}
        let read = |r: &rusqlite::Row<'_>| Ok((r.get(0)?, r.get(1)?, r.get(2)?));
        let Some(namespaces) = budget.read(
            c,
            "SELECT package,replace(name,'::','.'),owner_id FROM namespace_paths
             WHERE language=(SELECT id FROM atoms WHERE value='csharp') AND analyzed
             ORDER BY 1,2,3",
            &[1],
            read,
        )?
        else {
            return Ok(None);
        };
        let Some(members) = budget.read(
            c,
            "SELECT s.owner_id,a.value,s.id FROM symbols_rows s
             JOIN symbols_rows o ON o.id=s.owner_id AND o.file_id=s.file_id
             JOIN atoms a ON a.id=s.name
             WHERE o.kind_value=(SELECT id FROM atoms WHERE value='module')
               AND o.language=(SELECT id FROM atoms WHERE value='csharp')
             ORDER BY 1,2,3",
            &[1],
            read,
        )?
        else {
            return Ok(None);
        };
        Ok(Some(Self {
            namespaces,
            members,
        }))
    }

    fn matching<'a>(entries: &'a [Entry], owner: i64, name: &str) -> &'a [Entry] {
        let key = (owner, name);
        let start = entries.partition_point(|(id, s, _)| (*id, s.as_str()) < key);
        let after = &entries[start..];
        &after[..after.partition_point(|(id, s, _)| (*id, s.as_str()) == key)]
    }
}

impl Lookup<'_, '_> {
    // A missing namespace segment can be a type inside its parent. Walk
    // the prefixes once and record exactly the probes of the SQL path.
    pub(in crate::application::analysis::resolve) fn csharp_import(
        &mut self,
        context: &FileContext,
        module: &str,
        imported: Option<&str>,
        depth: usize,
    ) -> Result<bool> {
        let Some(index) = self.prepared.csharp.as_deref() else {
            return Ok(false);
        };
        if depth >= 32
            || self.prepared.module_exports
            || module.is_empty()
            || module.starts_with(['@', '.'])
            || module.contains([':', '\\'])
            || module.contains("..")
            || imported == Some("default")
        {
            return Ok(false);
        }
        let mut prefix = module;
        let mut level = depth;
        let owners = loop {
            if level >= 32 {
                self.reason = Some("alias or reexport cycle/depth limit");
                return Ok(true);
            }
            let found = Index::matching(&index.namespaces, context.package_id, prefix);
            self.dependency(
                "module",
                &smol_str::format_smolstr!("{}:{prefix}", context.package),
                !found.is_empty(),
            )?;
            if !found.is_empty() {
                break found;
            }
            if let Some((parent, _)) = prefix.rsplit_once('.') {
                level += 1;
                prefix = parent;
            } else {
                if matches!(prefix, "self" | "super" | "crate") {
                    self.reason = Some("explicit project module was not found");
                } else {
                    let mut key = format!("csharp:module:{}", module.replace('.', "::"));
                    if let Some(name) = imported
                        && (name != "*" || module == prefix)
                    {
                        key.push_str("::");
                        key.push_str(name);
                    }
                    self.external_target(&key)?;
                    self.reason = Some("external module API is not indexed");
                    self.rule = "explicit_external_import";
                }
                return Ok(true);
            }
        };
        let suffix;
        let name = if prefix.len() == module.len() {
            imported.filter(|n| *n != "*")
        } else {
            let mut path = module[prefix.len() + 1..].replace('.', "::");
            if let Some(name) = imported.filter(|n| *n != "*") {
                path.push_str("::");
                path.push_str(name);
            }
            suffix = path;
            Some(suffix.as_str())
        };
        let Some(name) = name else {
            for (_, _, owner) in owners {
                self.connection.cached_execute(
                    "INSERT OR IGNORE INTO resolution_candidates VALUES(?1)",
                    [owner],
                )?;
            }
            return Ok(true);
        };
        let (head, tail) = name
            .split_once("::")
            .map_or((name, None), |(a, b)| (a, Some(b)));
        let mut found = owners
            .iter()
            .flat_map(|(_, _, owner)| Index::matching(&index.members, *owner, head))
            .peekable();
        if found.peek().is_none() {
            self.rule = "explicit_module_export";
            return Ok(true);
        }
        // Only a real member traversal mutates prior internal or external
        // results. Leave independent wildcard branches intact on that path.
        let frame = if tail.is_some() {
            Some((self.external_scope()?, self.save_candidates()?))
        } else {
            None
        };
        for (_, _, id) in found {
            self.connection.cached_execute(
                "INSERT OR IGNORE INTO resolution_candidates VALUES(?1)",
                [id],
            )?;
        }
        if let (Some(member), Some((external, saved))) = (tail, frame) {
            self.members(member)?;
            self.restore_candidates(saved)?;
            self.finish_external_scope(external, true)?;
        }
        Ok(true)
    }
}
