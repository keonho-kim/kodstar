// Purpose: Rust 모듈 및 가장 가까운 상속 멤버를 같은 세대의 후보에서 선택.
// Pattern: Indexed Lookup.
// Usage: 일반 모듈과 멤버 해석기가 지원 범위 밖에서 기존 SQL 선택을 계속한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/rust/index.rs, crates/kodstar-core/src/application/analysis/resolve/members.rs, crates/kodstar-core/src/application/analysis/resolve/modules/exports.rs.

use super::super::work::fallback;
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

    pub(in crate::application::analysis::resolve) fn macros(
        &self,
        package: i64,
        name: &str,
    ) -> impl Iterator<Item = (i64, bool)> {
        let key = self.name(name);
        self.details.notes.iter().filter_map(move |note| {
            if note.kind.as_ref() != "rust_macro_export" {
                return None;
            }
            let symbol = self.symbol(note.symbol).ok()?;
            (symbol.package == package
                && symbol.kind.as_ref() == "macro"
                && Some(symbol.name_key) == key)
                .then_some((symbol.id, note.value.is_some()))
        })
    }
}

impl Lookup<'_, '_> {
    pub(in crate::application::analysis::resolve) fn indexed_module(
        &mut self,
        context: &FileContext,
        scope: u32,
        raw: &str,
        imported: Option<&str>,
        depth: usize,
    ) -> Result<ModuleSearch> {
        let Some(index) = self.ram.as_ref().map(|w| w.catalog) else {
            return Ok(ModuleSearch::UseSql);
        };
        if raw.starts_with('@') || raw.contains(['.', '\\']) {
            return Err(fallback());
        }
        let path = self.module_path(context, scope, raw)?;
        if path.contains(['.', '\\']) {
            return Err(fallback());
        }
        let providers = index.providers(context.package_id, &path);
        self.dependency(
            "module_provider",
            &lookup_keys::module_provider("rust", &context.package, &path),
            !providers.is_empty(),
        )?;
        if self.rust_exported_macro(context, scope, raw, imported)? {
            return Ok(ModuleSearch::Resolved);
        }
        if providers.is_empty() {
            return Ok(ModuleSearch::MissingProvider(path));
        }
        let work = self.ram.as_mut().ok_or_else(fallback)?;
        let Some(name) = imported.filter(|n| *n != "*") else {
            for p in providers {
                work.add(p.owner)?;
            }
            return Ok(ModuleSearch::Resolved);
        };
        let (head, tail) = name
            .split_once("::")
            .map_or((name, None), |(h, t)| (h, Some(t)));
        let head = head.trim_end_matches('!');
        let key = Language::Rust.lookup_key(head);
        let atom = index.name(&key);
        if let Some(key) = atom {
            for p in providers {
                for member in index.matches(p.owner, key) {
                    if index.symbol(member.id)?.kind.as_ref() != "macro" {
                        work.add(member.id)?;
                    }
                }
            }
        }
        let previous = self.namespace;
        if tail.is_some() {
            self.namespace = Namespace::Types;
        }
        self.rust_targets()?;
        self.namespace = previous;
        if self.has_candidates()? {
            if let Some(rest) = tail {
                self.members(rest)?;
            }
        } else {
            self.indexed_exports(context, providers, head, atom, tail, depth)?;
            self.rule = "explicit_module_export";
        }
        Ok(ModuleSearch::Resolved)
    }

    fn indexed_exports(
        &mut self,
        context: &FileContext,
        providers: &[Provider],
        head: &str,
        key: Option<i64>,
        tail: Option<&str>,
        depth: usize,
    ) -> Result<()> {
        let work = self.ram.as_ref().ok_or_else(fallback)?;
        let index = work.catalog;
        let exports = &index.details.exports;
        let mut hits = SmallVec::<[_; 4]>::new();
        // One file may supply more than one owner. Rank declarations only after
        // checking the owner and visit each binding exactly once, in ID order.
        for group in providers.chunk_by(|a, b| a.file == b.file) {
            let file = group[0].file;
            let start = exports.partition_point(|e| e.2.file < file);
            for (atom, id, record) in exports[start..].iter().take_while(|e| e.2.file == file) {
                let named = Some(*atom) == key || record.name == head;
                if !(named || head != "default" && record.name == "*") {
                    continue;
                }
                let Some(owner) = index.enclosing(file, record.scope, false)? else {
                    continue;
                };
                if group.iter().any(|p| p.owner == owner.id) {
                    work.charge(size_of::<(bool, i64, usize)>())?;
                    hits.push((!named, *id, record));
                }
            }
        }
        hits.sort_unstable_by_key(|h| (h.0, h.1));
        if let [(_, _, record)] = hits.as_slice()
            && let Some(next) =
                crate::application::analysis::resolve::paths::Jump::exported(record, head, tail)
        {
            self.jump = Some(next);
            return Ok(());
        }
        if let Some(&(star, _, _)) = hits.first() {
            for (_, _, record) in hits.iter().take_while(|h| h.0 == star) {
                self.resolve_export(context, record, head, tail, depth)?;
            }
        }
        Ok(())
    }

    pub(in crate::application::analysis::resolve) fn indexed_members(
        &mut self,
        name: &str,
    ) -> Result<bool> {
        let Some(work) = &mut self.ram else {
            return Ok(false);
        };
        let index = work.catalog;
        let key = index.name(name);
        let mut owners = std::mem::take(&mut work.ids);
        // Match qualified names only on the original receivers, as in the SQL
        // union. Inherited receivers participate in the nearest-owner walk.
        for owner in &owners {
            let symbol = index.symbol(*owner)?;
            if symbol.kind.as_ref() == "file" {
                continue;
            }
            if symbol.qualified.len() + name.len() > 4096 {
                return Err(fallback());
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
                work.add(found.id)?;
            }
        }
        let mut at = 0;
        while at < owners.len() {
            let owner = owners[at];
            at += 1;
            let Some(key) = key else { break };
            let members = index.matches(owner, key);
            if members.is_empty() {
                for &(_, base) in index.bases.borrow().range((owner, 0)..=(owner, i64::MAX)) {
                    if owners.contains(&base) {
                        continue;
                    }
                    work.charge(size_of::<i64>())?;
                    owners.push(base);
                }
            } else {
                for m in members {
                    work.add(m.id)?;
                }
            }
        }
        Ok(true)
    }

    pub(in crate::application::analysis::resolve) fn macro_owners(
        &mut self,
        member: &str,
    ) -> Result<()> {
        let work = self.ram.as_mut().ok_or_else(fallback)?;
        let index = work.catalog;
        for id in std::mem::take(&mut work.ids) {
            let s = index.symbol(id)?;
            let target = index.context(s.file_id)?;
            let module = match s.kind.as_ref() {
                "file" => target.module.clone(),
                "module" => format!("{}::{}", target.module, s.qualified),
                _ => continue,
            };
            self.module(
                target,
                s.local,
                &module,
                Some(member),
                self.member_depth + 1,
            )?;
        }
        Ok(())
    }
}
