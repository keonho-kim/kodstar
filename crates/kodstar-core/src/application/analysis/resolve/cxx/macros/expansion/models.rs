// Purpose: 사용 지점의 매크로 계약을 검증하고 그 효과와 타입 의존성을 기록한다.
// Pattern: Bounded Graph Reachability.
// Usage: 토큰 전개가 불가능한 사용만 검사하며 실행 여부나 실제 대체문은 가정하지 않는다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/macros/expansion.rs, crates/kodstar-core/src/infrastructure/parse/cxx/preprocessor/contracts.rs.

use super::{Index, Site};
use crate::{
    Cancellation,
    domain::diagnostics::Result,
    infrastructure::{
        index::cached::Sql,
        parse::cxx::preprocessor::{
            contracts::{Contract, Headers, complete_statement},
            pairs,
        },
    },
};
use rusqlite::{OptionalExtension, params};
use std::collections::{BTreeMap, BTreeSet};

// One source window shares a single union of header capabilities. The
// monotone union is independent of traversal order, including include cycles.
#[derive(Default)]
pub(super) struct Context {
    cached: Option<(i64, usize, Headers)>,
    pub(super) closing: BTreeSet<(i64, usize)>,
}

impl Context {
    pub(super) fn headers(
        &mut self,
        c: &Sql<'_>,
        index: Option<&Index>,
        file: i64,
        site: usize,
        cancel: &Cancellation,
    ) -> Result<Headers> {
        let cutoff = index.map_or(site, |i| i.cutoff(file, site as i64));
        if let Some((f, at, headers)) = self.cached
            && f == file
            && at == cutoff
        {
            return Ok(headers);
        }
        let mut pending = vec![file];
        let mut visited = BTreeSet::from([file]);
        let mut headers = Headers::default();
        let mut left = 4096;
        let mut q = c.cached_prepare(
            "SELECT m.value,i.target FROM cxx_include_conditions i JOIN atoms m ON m.id=i.module
             WHERE i.file=?1 AND i.site<?2 AND i.scope=0 ORDER BY i.site",
        )?;
        while let Some(current) = pending.pop() {
            cancel.check()?;
            let before = if current == file {
                site as i64
            } else {
                i64::MAX
            };
            let mut rows = q.query(params![current, before])?;
            while let Some(row) = rows.next()? {
                if left == 0 {
                    return Ok(Headers::default());
                }
                left -= 1;
                let raw = row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?;
                if let Some(header) = raw.strip_prefix("@include:") {
                    headers.observe(header.trim_matches(['<', '>']));
                }
                if let Some(next) = row.get::<_, Option<i64>>(1)?
                    && visited.insert(next)
                {
                    pending.push(next);
                }
            }
        }
        self.cached = Some((file, cutoff, headers));
        Ok(headers)
    }
}
impl Site<'_, '_, '_> {
    // A declaration may be ambiguous between a macro and a typedef.
    // Consult the ordered header graph before accepting either role.
    pub(super) fn declaration_role(&mut self, name: &str) -> Result<bool> {
        let mut active = self.memo.visible(
            self.c,
            self.index,
            self.file,
            self.root,
            self.position,
            Some(self.cancel),
        )?;
        if active.incomplete || active.may_be_undefined {
            return Ok(false);
        }
        if active.targets.is_empty()
            && self.header
            && !active.shadows_includer
            && let Some(inherited) = super::super::visibility::inherited(
                self.c,
                self.index,
                self.file,
                self.root,
                self.cancel,
                false,
            )?
        {
            active = inherited;
        }
        if active.targets.is_empty() {
            return Ok(self.c.cached_execute(
                "INSERT OR IGNORE INTO macro_expansions(fact,target,conditional,operand)
                 SELECT ?1,min(t.id),1,0 FROM symbols_rows t
                 WHERE t.name_key=(SELECT id FROM atoms WHERE value=?2)
                   AND t.kind_value=(SELECT id FROM atoms WHERE value='type') AND t.scope_id=0
                   AND t.condition IS NULL AND (t.file_id=?3 AND t.start_byte<?4 OR
                     EXISTS(SELECT 1 FROM cxx_include_conditions h WHERE h.file=?3 AND h.site<?4
                       AND h.scope=0 AND (h.target=t.file_id OR EXISTS(SELECT 1 FROM cxx_reach r WHERE r.source=h.target AND r.target=t.file_id))))
                 HAVING count(*)=1",
                 params![self.fact,name,self.file,self.position])?==1);
        }
        if active.targets.len() > 16 {
            return Ok(false);
        }
        for t in &active.targets {
            if !t.object_like
                || !self
                    .sources
                    .definition(self.c, t.id, name, self.cancel)?
                    .is_some_and(|d| d.declaration_modifier())
            {
                return Ok(false);
            }
        }
        for t in active.targets {
            self.c.cached_execute(
                "INSERT OR IGNORE INTO macro_expansions VALUES(?1,?2,1,0)",
                params![self.fact, t.id],
            )?;
        }
        self.effect(crate::MacroEffect::DeclarationModifier { name: name.into() })?;
        Ok(true)
    }

    pub(super) fn modeled(
        &mut self,
        context: &mut Context,
        name: &str,
        role: &str,
        source: &[u8],
    ) -> Result<bool> {
        let contract = Contract::recognize(name, role, source);
        let active = self.memo.visible(
            self.c,
            self.index,
            self.file,
            self.root,
            self.position,
            Some(self.cancel),
        )?;
        if active.incomplete
            || active.targets.len() > 16
            || active.shadows_includer && active.targets.is_empty()
        {
            return Ok(false);
        }
        if role == "block-control"
            && !active.may_be_undefined
            && !active.targets.is_empty()
            && let Some((offset, close)) = pairs::following(source, name)
            && let Some(key) = self
                .c
                .cached_row(
                    "SELECT id FROM atoms WHERE value='@native-macro:'||?1",
                    [close],
                    |r| r.get(0),
                )
                .optional()?
        {
            let at = self.position + offset;
            let ending =
                self.memo
                    .visible(self.c, self.index, self.file, key, at, Some(self.cancel))?;
            if !ending.incomplete
                && !ending.may_be_undefined
                && active.targets.len() == ending.targets.len()
                && self.paired(&active.targets, name, &ending.targets, close)?
            {
                // Two sides share a condition partition. A close in a
                // subsequent file or another scope cannot satisfy this pair.
                context
                    .closing
                    .retain(|&(f, p)| f == self.file && p > self.position);
                if context.closing.len() < 64 {
                    context.closing.insert((self.file, at));
                    return Ok(true);
                }
            }
        }
        let Some(contract) = contract else {
            if active.may_be_undefined
                || active.targets.is_empty()
                || !matches!(role, "outer" | "field-type" | "statement-call")
            {
                return Ok(false);
            }
            for target in active.targets {
                let Some(def) = self
                    .sources
                    .definition(self.c, target.id, name, self.cancel)?
                else {
                    return Ok(false);
                };
                if role == "outer" {
                    if !def.registered_test(source)
                        || !Contract::test_framework(context.headers(
                            self.c,
                            self.index,
                            self.file,
                            self.position,
                            self.cancel,
                        )?)
                    {
                        return Ok(false);
                    }
                } else if !def.transparent_statement() || !complete_statement(source) {
                    return Ok(false);
                }
            }
            return Ok(true);
        };
        if contract.is_queue() && role == "field-type" && !active.targets.is_empty() {
            // Compatibility headers may define a structure temporarily and
            // remove it after use. All providers must expose the same role.
            if self.c.cached_row("SELECT EXISTS(SELECT 1 FROM bindings_rows WHERE file_id=?1 AND name_key=?2 AND start_byte<?3 AND kind=(SELECT id FROM atoms WHERE value='native_macro_undef'))",params![self.file,self.root,self.position],|r|r.get::<_,bool>(0))? {return Ok(false)}
            for provider in active.targets {
                let Some(def) = self
                    .sources
                    .definition(self.c, provider.id, name, self.cancel)?
                else {
                    return Ok(false);
                };
                if !def.queue_field() {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        if active.may_be_undefined {
            return Ok(false);
        }
        for provider in &active.targets {
            let path:String=self.c.cached_row(
                "SELECT f.display_path FROM symbols_rows s JOIN files f ON f.id=s.file_id WHERE s.id=?1",
                [provider.id], |r|r.get(0))?;
            if !contract.provider(&path) {
                return Ok(false);
            }
        }
        let included =
            context.headers(self.c, self.index, self.file, self.position, self.cancel)?;
        if contract.supported(included) || !active.targets.is_empty() && contract.declares_matcher()
        {
            return Ok(true);
        }
        let condition=self.c.cached_row("SELECT coalesce(a.value,'') FROM facts_rows f LEFT JOIN atoms a ON a.id=f.condition WHERE f.id=?1",[self.fact],|r|r.get::<_,String>(0))?;
        Ok(contract.guard(&condition, name))
    }
}

impl Site<'_, '_, '_> {
    // Compare the transfer functions under each guard, without generating
    // a Cartesian product of infeasible opening and closing branches.
    fn paired(
        &mut self,
        open: &[super::super::visibility::Target],
        start: &str,
        close: &[super::super::visibility::Target],
        end: &str,
    ) -> Result<bool> {
        let mut guards = BTreeMap::new();
        let mut exceptional = false;
        for (opening, name, targets) in [(true, start, open), (false, end, close)] {
            for target in targets {
                if target.object_like != opening {
                    return Ok(false);
                }
                let owner: (i64, Option<i64>) = self.c.cached_row(
                    "SELECT file_id,condition FROM symbols_rows WHERE id=?1",
                    [target.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                let Some(def) = self
                    .sources
                    .definition(self.c, target.id, name, self.cancel)?
                else {
                    return Ok(false);
                };
                let Some(changes_depth) = def.exception_boundary(opening) else {
                    return Ok(false);
                };
                if opening {
                    exceptional |= changes_depth;
                    if guards.insert(owner, changes_depth).is_some() {
                        return Ok(false);
                    }
                } else if guards.remove(&owner) != Some(changes_depth) {
                    return Ok(false);
                }
            }
        }
        Ok(exceptional && guards.is_empty())
    }
}

impl Site<'_, '_, '_> {
    // Recognition of a library interface and lookup of an argument are
    // separate proofs. Never guess a fixture or element from another file.
    pub(super) fn effect(&self, effect: crate::MacroEffect) -> Result<()> {
        use crate::MacroEffect::*;
        let payload = serde_json::to_string(&effect)
            .map_err(|e| crate::Error::caused_by("encode native macro effect", e))?;
        self.c.cached_execute(
            "INSERT OR IGNORE INTO macro_effects(fact,payload) VALUES(?1,?2)",
            params![self.fact, payload],
        )?;
        let operand = match &effect {
            RegisterTest {
                fixture: Some(t), ..
            }
            | RegisterListener { listener: t }
            | QueueEntry { element: t }
            | QueueHead { element: t, .. }
            | StackType { element: t, .. } => t,
            _ => return Ok(()),
        };
        // Only an unqualified, uniquely visible top-level declaration can
        // enter the inferred graph. Conditional or shadowed operands retain
        // their spelling in the effect even when they have no local edge.
        self.c.cached_execute(
            "INSERT OR IGNORE INTO macro_expansions(fact,target,conditional,operand)
             SELECT ?1,min(s.id),0,1 FROM symbols_rows s
             WHERE s.file_id=?2 AND s.name=(SELECT id FROM atoms WHERE value=?3) AND s.start_byte<?4
             HAVING count(*)=1 AND min(s.scope_id)=0 AND min(s.condition) IS NULL
             AND min(s.kind_value) IN (SELECT id FROM atoms WHERE value IN ('class','struct','type'))
             AND NOT EXISTS(SELECT 1 FROM facts_rows f WHERE f.id=?1 AND f.condition IS NOT NULL)
             AND NOT EXISTS(SELECT 1 FROM bindings_rows b WHERE b.file_id=?2 AND b.start_byte<?4
                 AND b.name_key=(SELECT id FROM atoms WHERE value='@native-macro:'||?3))",
             params![self.fact,self.file,operand,self.position])?;
        Ok(())
    }
}
