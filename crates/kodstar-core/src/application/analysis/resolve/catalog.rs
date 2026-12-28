// Purpose: 같은 분석 세대에서 작업자들이 공유할 언어 공통 선언·상속 색인을 구성한다.
// Pattern: Immutable Snapshot.
// Usage: 전체 분석의 기반 관계가 확정된 뒤 작성하고 마지막 해석 작업자가 반환한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/catalog/members.rs, crates/kodstar-core/src/application/analysis/resolve/prepared.rs, crates/kodstar-core/src/application/analysis/resolve/atoms.rs.

mod jvm;
mod members;
mod packages;
mod php;

use super::{atoms::Atoms, budget::Budget};
use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use rusqlite::Connection;
use std::cmp::Ordering;

// Slots are addressed by persistent symbol ID. Zero is never an indexed ID.
// Sorting an owner/name column leaves all other columns in symbol order.
type Member = (u32, u32, u32);
type Module = (u32, u32, u32);

pub(super) struct Catalog {
    pub(super) atoms: Atoms,
    packages: packages::Packages,
    php: Option<php::Names>,
    jvm: Option<jvm::Imports>,
    terms: Vec<u32>,
    canonical: Vec<u32>,
    qualified: Vec<u32>,
    modules: Vec<Module>,
    members: Vec<Member>,
    keyed: Vec<Member>,
    by_path: Vec<(u32, u32)>,
    bases: Vec<(u32, u32)>,
    pub(super) bytes: usize,
}

impl Catalog {
    pub(super) fn load(
        c: &Connection,
        limit: usize,
        cancel: &Cancellation,
    ) -> Result<Option<Self>> {
        cancel.check()?;
        let (last, count, keyed, ordinary): (i64, usize, bool, bool) = c.query_row(
            "SELECT coalesce(max(id),0), count(*),coalesce(max(name<>name_key),0),
             coalesce(min(id)>0,0) FROM symbols_rows",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        // Large gaps or IDs wider than a slot retain the full SQL representation.
        if !ordinary || last > i64::from(u32::MAX) || last as usize > count.saturating_mul(4) {
            return Ok(None);
        }
        let slots = last as usize + 1;
        let mut budget = Budget {
            remaining: limit,
            cancel,
        };
        let Some(mut canonical) = budget.vector::<u32>(slots) else {
            return Ok(None);
        };
        let Some(mut qualified) = budget.vector::<u32>(slots) else {
            return Ok(None);
        };
        let Some(mut modules) = budget.vector::<Module>(slots) else {
            return Ok(None);
        };
        let Some(mut members) = budget.vector::<Member>(count) else {
            return Ok(None);
        };
        let Some(mut by_path) = budget.vector::<(u32, u32)>(count) else {
            return Ok(None);
        };
        let Some(mut keyed) = budget.vector::<Member>(if keyed { count } else { 0 }) else {
            return Ok(None);
        };
        let Some(atoms) = Atoms::load(c, budget.remaining, cancel)? else {
            return Ok(None);
        };
        budget.remaining -= atoms.bytes();
        let Some(terms) = budget.read(c, "SELECT id FROM atoms ORDER BY value", &[], |r| {
            r.get::<_, u32>(0)
        })?
        else {
            return Ok(None);
        };
        let Some(bases)=budget.read(c,"SELECT DISTINCT source_id,target_id FROM resolution_member_bases ORDER BY source_id,target_id",
            &[],|r|Ok((r.get(0)?,r.get(1)?)))? else{return Ok(None)};
        let Some(packages) = packages::Packages::load(c, &mut budget)? else {
            return Ok(None);
        };
        canonical.resize(slots, 0);
        qualified.resize(slots, 0);
        modules.resize(slots, (0, 0, 0));
        let mut select = c.prepare(
            "SELECT s.id,coalesce(a.canonical_id,s.id),coalesce(o.canonical_id,s.owner_id),
                s.name,s.name_key,s.qualified_id,f.language,f.package,f.module,
                s.kind_value IS NOT (SELECT id FROM atoms WHERE value='file')
                AND s.language IS NOT (SELECT id FROM atoms WHERE value='scala')
             FROM symbols_rows s CROSS JOIN files_rows f ON f.id=s.file_id
             LEFT JOIN symbol_aliases a ON a.symbol_id=s.id
             LEFT JOIN symbol_aliases o ON o.symbol_id=s.owner_id",
        )?;
        let mut rows = select.query([])?;
        while let Some(r) = rows.next()? {
            cancel.check()?;
            let id = r.get::<_, u32>(0)?;
            let slot = id as usize;
            canonical[slot] = r.get(1)?;
            let name = r.get::<_, u32>(5)?;
            by_path.push((name, id));
            if r.get::<_, bool>(9)? {
                qualified[slot] = name;
            }
            modules[slot] = (r.get(6)?, r.get(7)?, r.get(8)?);
            if let Some(owner) = r.get::<_, Option<u32>>(2)? {
                members.push((owner, r.get(3)?, id));
                if keyed.capacity() != 0 {
                    keyed.push((owner, r.get(4)?, id));
                }
            }
        }
        members.sort_unstable();
        cancel.check()?;
        keyed.sort_unstable();
        by_path.sort_unstable();
        cancel.check()?;
        let mut extra = Budget {
            remaining: budget.remaining,
            cancel,
        };
        let php = php::Names::load(c, &mut extra)?;
        if php.is_some() {
            budget.remaining = extra.remaining;
        }
        extra.remaining = budget.remaining;
        let jvm = jvm::Imports::load(c, &mut extra)?;
        if jvm.is_some() {
            budget.remaining = extra.remaining;
        }
        tracing::info!(
            php = php.is_some(),
            jvm = jvm.is_some(),
            "language lookup indexes"
        );
        Ok(Some(Self {
            jvm,
            php,
            atoms,
            packages,
            terms,
            canonical,
            qualified,
            modules,
            members,
            keyed,
            by_path,
            bases,
            bytes: limit - budget.remaining,
        }))
    }

    pub(super) fn term(&self, compare: impl Fn(&str) -> Ordering) -> rusqlite::Result<Option<u32>> {
        let mut range = self.terms.as_slice();
        while !range.is_empty() {
            let mid = range.len() / 2;
            let id = range[mid];
            match compare(self.atoms.get(i64::from(id))?) {
                Ordering::Less => range = &range[mid + 1..],
                Ordering::Greater => range = &range[..mid],
                Ordering::Equal => return Ok(Some(id)),
            }
        }
        Ok(None)
    }

    pub(super) fn canonical(&self, id: i64) -> Option<i64> {
        self.canonical
            .get(usize::try_from(id).ok()?)
            .copied()
            .filter(|id| *id > 0)
            .map(i64::from)
    }
}
