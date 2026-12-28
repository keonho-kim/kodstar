// Purpose: C/C++ 전역 헤더 경로와 이름을 세대별로 정렬해 반복 모듈 탐색을 줄인다.
// Pattern: Bounded Inverted Index.
// Usage: scope_imports와 직접 호출 판정이 공용 읽기 전용 색인에서 후보를 찾는다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/wildcard.rs, crates/kodstar-core/src/application/analysis/resolve/budget.rs.

use super::{headers, reach::Reach};
use crate::application::analysis::resolve::{Lookup, budget::Budget, sets::Keys};
use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use rusqlite::Connection;
use smol_str::SmolStr;

struct Include {
    file: i64,
    site: usize,
    // Preserve the selected file separately from its reachability component.
    target: Option<i64>,
    file_target: Option<i64>,
    module: i64,
    conditional: bool,
    inferred: bool,
    slot: usize,
}
impl Include {
    fn rank(&self) -> (bool, usize) {
        (!(self.conditional || self.inferred), self.site)
    }
}
struct Provider {
    name: SmolStr,
    file: i64,
    symbol: i64,
}
pub(in crate::application::analysis::resolve) struct Index {
    includes: Vec<Include>,
    by_module: Vec<usize>,
    providers: Vec<Provider>,
    reach: Reach,
    functions: Option<Keys>,
    pub(in crate::application::analysis::resolve) bytes: usize,
}

impl Index {
    pub(in crate::application::analysis::resolve) fn load(
        c: &Connection,
        limit: usize,
        cancel: &Cancellation,
    ) -> Result<Option<Self>> {
        let mut budget = Budget {
            remaining: limit,
            cancel,
        };
        let Some(includes) = budget.read(
            c,
            "SELECT file,site,(SELECT root FROM cxx_roots r WHERE r.file=i.target),conditional,inferred,
            dense_rank() OVER (PARTITION BY file ORDER BY module)-1, i.target,i.module
          FROM cxx_include_conditions i WHERE scope=0 ORDER BY file,ordinal",
            &[],
            |r| {
                Ok(Include {
                    file: r.get(0)?,
                    site: r.get(1)?,
                    target: r.get(2)?,
                    conditional: r.get(3)?,
                    inferred: r.get(4)?,
                    slot: r.get(5)?,
                    file_target: r.get(6)?,
                    module: r.get(7)?,
                })
            },
        )?
        else {
            return Ok(None);
        };
        if includes.is_empty() {
            return Ok(None);
        }
        let Some(mut by_module) = budget.vector(includes.len()) else {
            return Ok(None);
        };
        by_module.extend(0..includes.len());
        by_module.sort_unstable_by_key(|&i| (includes[i].file, includes[i].module));
        let Some(reach) = Reach::load(c, &mut budget)? else {
            return Ok(None);
        };
        let Some(providers) = budget.read(
            c,
            "SELECT a.value,s.file_id,s.id FROM symbols_rows s
            JOIN atoms a ON a.id=s.name_key JOIN symbols_rows o ON o.id=s.owner_id
            WHERE s.name=s.name_key AND s.kind_value IS NOT (SELECT id FROM atoms WHERE value='macro')
              AND o.kind_value=(SELECT id FROM atoms WHERE value='file')
              AND s.file_id IN (SELECT target FROM cxx_paths)
            ORDER BY a.value,s.file_id,s.id",
            &[0],
            |r| Ok(Provider {
                name: r.get_ref(0)?.as_str()?.into(),
                file: r.get(1)?,
                symbol: r.get(2)?,
            }),
        )? else {
            return Ok(None);
        };
        let functions = Keys::load(
            c,
            &mut budget,
            "SELECT DISTINCT name_key AS id FROM symbols_rows
             WHERE kind_value=(SELECT id FROM atoms WHERE value='function') AND scope_id=0",
        )?;
        Ok(Some(Self {
            includes,
            by_module,
            providers,
            reach,
            functions,
            bytes: limit - budget.remaining,
        }))
    }

    // Each spelling may have multiple sites. An include fact owns only
    // its exact occurrence, while other facts prefer the latest firm edge.
    pub(super) fn at(
        &self,
        file: i64,
        module: i64,
        position: usize,
        exact: bool,
    ) -> Option<(bool, Option<i64>, bool)> {
        let key = (file, module);
        let edges = &self.includes;
        let start = self
            .by_module
            .partition_point(|&i| (edges[i].file, edges[i].module) < key);
        self.by_module[start..]
            .iter()
            .map(|&i| &edges[i])
            .take_while(|edge| (edge.file, edge.module) == key)
            .filter(|e| e.site <= position && (!exact || e.site == position))
            .max_by_key(|e| e.rank())
            .map(|e| (e.conditional, e.file_target, e.inferred))
    }

    // Forwarded calls and receiver names can differ from the fact's atom.
    // A negative result is safe only for the exact spelling.
    pub(super) fn excludes_function(&self, lookup: &Lookup<'_, '_>, name: &str) -> Result<bool> {
        let (Some(keys), Some(id), Some(catalog)) = (
            &self.functions,
            lookup.expression_atom,
            &lookup.prepared.catalog,
        ) else {
            return Ok(false);
        };
        Ok(!keys.contains(id) && catalog.atoms.get(id)? == name)
    }

    fn edges(&self, file: i64) -> &[Include] {
        let first = self.includes.partition_point(|i| i.file < file);
        let rest = &self.includes[first..];
        &rest[..rest.partition_point(|i| i.file == file)]
    }
    fn named(&self, name: &str) -> &[Provider] {
        let first = self.providers.partition_point(|p| p.name.as_str() < name);
        let rest = &self.providers[first..];
        &rest[..rest.partition_point(|p| p.name.as_str() == name)]
    }
    // Follow the same precedence as visible_include. Repeated spellings
    // share a dense slot. Prefer a firm path, then the last preceding site.
    pub(in crate::application::analysis::resolve) fn lookup(
        &self,
        lookup: &mut Lookup<'_, '_>,
        name: &str,
        site: usize,
    ) -> Result<Option<bool>> {
        let edges = self.edges(lookup.origin_file);
        if edges.is_empty() {
            return Ok(Some(false));
        }
        let providers = self.named(name);
        if lookup.relation == "includes"
            || edges.len() > 1024
            || providers.len().saturating_mul(edges.len()) > 16384
        {
            return Ok(None);
        }
        let mut selected = smallvec::SmallVec::<[Option<&Include>; 32]>::new();
        selected.resize(edges.len(), None);
        for edge in edges.iter().filter(|e| e.site <= site) {
            if selected[edge.slot].is_none_or(|old: &Include| edge.rank() > old.rank()) {
                selected[edge.slot] = Some(edge);
            }
        }
        for edge in edges.iter().filter_map(|i| selected[i.slot]) {
            if edge.conditional {
                lookup.candidate_only = true;
                lookup.reason = Some("include has an unevaluated preprocessing condition");
            }
            let Some(target) = edge.target else {
                lookup
                    .reason
                    .get_or_insert("configured or explicit local module target is not indexed");
                continue;
            };
            let mut matched = false;
            let mut saved = None;
            for provider in providers {
                if self.reach.contains(target, provider.file) {
                    if !matched {
                        saved = lookup.save_candidates()?;
                    }
                    lookup.connection.cached_execute(
                        "INSERT OR IGNORE INTO resolution_candidates VALUES(?1)",
                        [provider.symbol],
                    )?;
                    matched = true;
                }
            }
            if matched {
                if edge.inferred {
                    lookup.candidate_only = true;
                    lookup.reason = Some(headers::UNVERIFIED);
                }
                lookup.cxx_targets()?;
                lookup.cpp_member_condition()?;
                lookup.restore_candidates(saved)?;
            } else {
                lookup.rule = "explicit_module_export";
            }
        }
        Ok(Some(true))
    }

    pub(super) fn calls(
        &self,
        lookup: &Lookup<'_, '_>,
        name: &str,
        site: usize,
    ) -> Result<Option<(bool, bool, bool)>> {
        let edges = self.edges(lookup.origin_file);
        if edges.is_empty() {
            return Ok(Some((false, false, false)));
        }
        let providers = self.named(name);
        if providers.len().saturating_mul(edges.len()) > 16384 {
            return Ok(None);
        }
        let mut found = false;
        let mut uncertain = false;
        for provider in providers {
            let mut proof = None;
            for edge in edges.iter().filter(|i| i.site < site) {
                if edge
                    .target
                    .is_some_and(|target| self.reach.contains(target, provider.file))
                {
                    let weak = edge.conditional || edge.inferred;
                    proof = Some(weak);
                    if !weak {
                        break;
                    }
                }
            }
            if let Some(weak) = proof {
                found = true;
                uncertain |= weak;
                lookup.connection.cached_execute(
                    "INSERT OR IGNORE INTO resolution_candidates VALUES(?1)",
                    [provider.symbol],
                )?;
            }
        }
        Ok(Some((true, found, uncertain)))
    }
}
