// Purpose: Rust 모듈 및 가장 가까운 상속 멤버를 같은 세대의 후보에서 선택.
// Pattern: Indexed Lookup.
// Usage: 일반 모듈과 멤버 해석기가 지원 범위 밖에서 기존 SQL 선택을 계속한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/rust/index.rs, crates/kodstar-core/src/application/analysis/resolve/members.rs, crates/kodstar-core/src/application/analysis/resolve/modules/exports.rs.

use super::{Index, Member, ModuleSearch, Provider};
use crate::application::analysis::resolve::{FileContext, Lookup};
use crate::domain::{
    diagnostics::Result,
    languages::Language,
    resolve::{lookup_keys, namespaces::Namespace},
};
use smallvec::SmallVec;

impl Index {
    fn name(&self, key: &str) -> Option<i64> {
        let i = self
            .names
            .binary_search_by(|(s, _)| s.as_ref().cmp(key))
            .ok()?;
        Some(self.names[i].1)
    }

    fn providers(&self, package: i64, path: &str) -> &[Provider] {
        let start = self
            .providers
            .partition_point(|p| (p.package, p.path.as_ref()) < (package, path));
        let rest = &self.providers[start..];
        &rest[..rest.partition_point(|p| p.package == package && p.path.as_ref() == path)]
    }

    fn matches(&self, owner: i64, key: i64) -> &[Member] {
        let start = self
            .members
            .partition_point(|m| (m.owner, m.key) < (owner, key));
        let rest = &self.members[start..];
        &rest[..rest.partition_point(|m| m.owner == owner && m.key == key)]
    }

    fn exports(&self, providers: &[Provider], key: Option<i64>) -> bool {
        let star = self.name("*");
        providers.iter().any(|p| {
            [key, star]
                .into_iter()
                .flatten()
                .any(|k| self.exports.binary_search(&(p.file, k)).is_ok())
        })
    }
}

impl Lookup<'_, '_> {
    // UseSql delegates both lookup and evidence to SQL. A known absent provider
    // must still run the parent-path and external-target logic of module_targets.
    pub(in crate::application::analysis::resolve) fn indexed_module(
        &mut self,
        context: &FileContext,
        scope: u32,
        raw: &str,
        imported: Option<&str>,
    ) -> Result<ModuleSearch> {
        let Some(index) = &self.prepared.index else {
            return Ok(ModuleSearch::UseSql);
        };
        if self.language != Language::Rust
            || context.language != Language::Rust
            || self.namespace == Namespace::Macros
            || raw.starts_with('@')
            || raw.contains(['.', '\\'])
        {
            return Ok(ModuleSearch::UseSql);
        }
        let path = self.module_path(context, scope, raw)?;
        if path.contains(['.', '\\']) {
            return Ok(ModuleSearch::UseSql);
        }
        let providers = index.providers(context.package_id, &path);
        let name = imported.filter(|n| *n != "*");
        let spelling = name.unwrap_or_default();
        let (head, tail) = spelling
            .split_once("::")
            .map_or((spelling, None), |(h, t)| (h, Some(t)));
        let head = head.trim_end_matches('!');
        let key = index.name(head);
        if providers.len() > 128
            || name.is_some() && (head.contains("r#") || index.exports(providers, key))
        {
            return Ok(ModuleSearch::UseSql);
        }
        self.dependency(
            "module_provider",
            &lookup_keys::module_provider("rust", &context.package, &path),
            !providers.is_empty(),
        )?;
        if providers.is_empty() {
            return Ok(ModuleSearch::MissingProvider(path));
        }
        let mut inserted = false;
        for p in providers {
            if name.is_none() {
                self.connection.cached_execute(
                    "INSERT OR IGNORE INTO resolution_candidates VALUES(?1)",
                    [p.owner],
                )?;
            } else if let Some(key) = key {
                for m in index.matches(p.owner, key) {
                    if !m.is_macro {
                        self.connection.cached_execute(
                            "INSERT OR IGNORE INTO resolution_candidates VALUES(?1)",
                            [m.id],
                        )?;
                        inserted = true;
                    }
                }
            }
        }
        if name.is_none() {
            return Ok(ModuleSearch::Resolved);
        }
        if inserted {
            let original = self.namespace;
            if tail.is_some() {
                self.namespace = Namespace::Types;
            }
            let filtered = self.rust_targets();
            self.namespace = original;
            filtered?;
            let found: bool = self.connection.cached_row(
                "SELECT EXISTS(SELECT 1 FROM resolution_candidates)",
                [],
                |r| r.get(0),
            )?;
            if found {
                if let Some(rest) = tail {
                    self.members(rest)?;
                }
                return Ok(ModuleSearch::Resolved);
            }
        }
        self.rule = "explicit_module_export";
        Ok(ModuleSearch::Resolved)
    }

    pub(in crate::application::analysis::resolve) fn indexed_members(
        &self,
        name: &str,
    ) -> Result<bool> {
        let Some(index) = &self.prepared.index else {
            return Ok(false);
        };
        if self.language != Language::Rust {
            return Ok(false);
        }
        let key = index.name(name);
        // The union of nearest declarations is independent of the starting
        // receiver. Bound cyclic and highly connected graphs before writing.
        let mut owners = SmallVec::<[i64; 16]>::new();
        let mut hits = SmallVec::<[i64; 16]>::new();
        let mut query = self
            .connection
            .cached_prepare("SELECT id FROM resolution_candidates LIMIT 129")?;
        for id in query.query_map([], |r| r.get::<_, i64>(0))? {
            if owners.len() == 128 {
                return Ok(false);
            }
            owners.push(id?);
        }
        drop(query);
        // Match qualified names only on the original receivers, as in the SQL
        // union. Inherited receivers participate in the nearest-owner walk.
        for owner in &owners {
            let Ok(at) = index.symbols.binary_search_by_key(owner, |s| s.id) else {
                return Ok(false);
            };
            let symbol = &index.symbols[at];
            if symbol.file {
                continue;
            }
            if symbol.qualified.len() + name.len() > 4096 {
                return Ok(false);
            }
            let path = format!("{}::{name}", symbol.qualified);
            let target = (symbol.package, symbol.module, path.as_str());
            let start = index
                .by_path
                .partition_point(|&i| index.symbols[i].key() < target);
            for &i in &index.by_path[start..] {
                let found = &index.symbols[i];
                if found.key() != target {
                    break;
                }
                if hits.len() == 128 {
                    return Ok(false);
                }
                hits.push(found.id);
            }
        }
        let mut at = 0;
        while at < owners.len() {
            let owner = owners[at];
            at += 1;
            let Some(key) = key else { break };
            let members = index.matches(owner, key);
            if members.is_empty() {
                let i = index.bases.partition_point(|&(from, _)| from < owner);
                for &(_, base) in index.bases[i..].iter().take_while(|e| e.0 == owner) {
                    if owners.contains(&base) {
                        continue;
                    }
                    if owners.len() == 128 {
                        return Ok(false);
                    }
                    owners.push(base);
                }
            } else {
                if hits.len() + members.len() > 128 {
                    return Ok(false);
                }
                hits.extend(members.iter().map(|m| m.id));
            }
        }
        self.connection
            .cached_execute("DELETE FROM resolution_candidates", [])?;
        for id in hits {
            self.connection.cached_execute(
                "INSERT OR IGNORE INTO resolution_candidates VALUES(?1)",
                [id],
            )?;
        }
        Ok(true)
    }
}
