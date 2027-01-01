// Purpose: Join call sites to summaries once per ordered block while preserving call identity.
// Pattern: Bounded merge of a dependency-ordered stream and a sparse call index.
// Usage: The writer and the flow view both bind offsets relative to each callable.
// Related: crates/kodstar-core/src/application/analysis/graph.rs, crates/kodstar-core/src/application/query/flow.rs.

use super::{
    Function,
    rules::{Bindings, Callee, Calls},
};
use crate::{Cancellation, Error, Result, domain::program::Summary};
use prost::Message;
use rusqlite::{Connection, OptionalExtension, params};
use smallvec::SmallVec;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

const EDGES: &str = "CROSS JOIN graph_edges e ON e.source_id=s.id
 CROSS JOIN facts_rows f ON f.id=e.fact_id AND f.start_byte>=s.start_byte
    AND (f.relation=(SELECT id FROM atoms WHERE value='calls') AND
        (e.inferred=0 OR e.rule_id IN (SELECT id FROM relation_texts WHERE value IN ('factory_allocation','static_member_invocation','injected_member')))
     OR f.relation=(SELECT id FROM atoms WHERE value='references') AND e.inferred=0
        AND e.rule_id=(SELECT id FROM relation_texts WHERE value='explicit_function_value_reference'))";

type Sites = SmallVec<[(u32, i64); 2]>;
#[derive(Default)]
pub(in crate::application) struct Block {
    links: Option<BTreeMap<i64, Sites>>,
    recent: BTreeMap<i64, Arc<Summary>>,
    remaining: usize,
}
impl Block {
    pub(super) fn load(
        c: &Connection,
        work: &[Function],
        budget: usize,
        cancel: &Cancellation,
    ) -> Result<Self> {
        let mut result = Self {
            remaining: budget / 2,
            ..Self::default()
        };
        let Some(last) = work.last() else {
            return Ok(result);
        };
        if work.len() < 4
            || !work
                .iter()
                .any(|f| f.ir.exports().any(|(_, term)| !term.through.is_empty()))
        {
            return Ok(result);
        }
        let mut stmt = c.prepare_cached(&format!(
            "SELECT q.id,f.start_byte-s.start_byte,e.target_id FROM flow_queue q
            CROSS JOIN symbols_rows s ON s.id=q.id {EDGES}
            WHERE (q.region,q.rank,q.id)<=(?1,?2,?3)"
        ))?;
        let mut rows = stmt.query(params![last.region, last.rank, last.id])?;
        let mut links = BTreeMap::<i64, Sites>::new();
        let mut allowance = budget / 2;
        while let Some(row) = rows.next()? {
            cancel.check()?;
            let sites = links.entry(row.get(0)?).or_default();
            let cost = if sites.is_empty() { 160 } else { 32 };
            if allowance < cost {
                return Ok(result);
            }
            allowance -= cost;
            sites.push((row.get(1)?, row.get(2)?));
        }
        result.links = Some(links);
        Ok(result)
    }
    pub(super) fn remember(&mut self, id: i64, value: Summary) {
        let cost = value
            .effects
            .iter()
            .map(|e| e.encoded_len() + 128)
            .sum::<usize>()
            + 128;
        if cost <= self.remaining {
            self.recent.insert(id, Arc::new(value));
            self.remaining -= cost;
        }
    }
    pub(in crate::application) fn bindings<'a>(
        &self,
        c: &Connection,
        id: i64,
        members: &BTreeSet<i64>,
        terms: impl Iterator<Item = &'a crate::domain::program::Transfer>,
        mut arguments: Vec<crate::domain::program::Arguments>,
        export: Option<&crate::domain::program::Program>,
    ) -> Result<Calls> {
        let mut keywords = BTreeMap::<u32, u32>::new();
        let mut permutations = BTreeMap::new();
        let mut producers = SmallVec::<[u32; 4]>::new();
        if let Some(site) = export.and_then(|p| p.producer) {
            producers.push(site);
        }
        let mut demand = terms
            .flat_map(|term| {
                producers.extend(term.guards.iter().filter_map(|g| g.producer));
                term.through.iter()
            })
            .map(|frame| {
                if frame.environment != 0
                    && !arguments[frame.environment as usize - 1]
                        .keywords
                        .is_empty()
                {
                    keywords.insert(frame.site, frame.environment);
                }
                frame.site
            })
            .collect::<SmallVec<[u32; 4]>>();
        let relays = export.map_or(&[][..], |p| p.relays.as_slice());
        for r in relays {
            demand.push(r.site);
            if !arguments[r.environment as usize - 1].keywords.is_empty() {
                keywords.insert(r.site, r.environment);
            }
        }
        for args in &arguments {
            producers.extend(args.producers.as_chunks::<2>().0.iter().map(|v| v[1]));
        }
        demand.extend(producers.iter().copied());
        if demand.is_empty() {
            return Ok(Calls::default());
        }
        let with_callbacks = arguments.iter().any(|env| !env.references.is_empty());
        if with_callbacks {
            demand.extend(
                arguments
                    .iter()
                    .flat_map(|env| env.references.as_chunks::<2>().0.iter().map(|pair| pair[1])),
            );
        }
        demand.sort_unstable();
        demand.dedup();
        let mut out = Bindings::new();
        // A target may appear at hundreds of distinct argument positions.
        // Only the environment varies. Charge and decode each body once.
        let mut decoded = BTreeMap::<i64, Arc<Summary>>::new();
        let mut limit: usize = 1024 * 1024;
        let mut bind = |site: u32, target: i64| -> Result<()> {
            if demand.binary_search(&site).is_err() {
                return Ok(());
            }
            let vacant = match out.entry(site) {
                std::collections::btree_map::Entry::Occupied(mut occupied) => {
                    occupied.insert(Callee::Missing);
                    return Ok(());
                }
                std::collections::btree_map::Entry::Vacant(slot) => slot,
            };
            if limit < 96 {
                return Err(Error::new(
                    crate::ErrorKind::Limit,
                    "call summary budget exhausted",
                ));
            }
            limit -= 96;
            if let Some(&env) = keywords.get(&site) {
                let bytes = c.prepare_cached("SELECT p.body FROM symbols_rows s JOIN program_ir p ON p.file_id=s.file_id AND p.local_id=s.local_id WHERE s.id=?")?
                    .query_row([target],|r|r.get::<_,Vec<u8>>(0)).optional()?;
                let Some(bytes) = bytes else {
                    vacant.insert(Callee::Missing);
                    return Ok(());
                };
                let params = crate::domain::program::Program::read(&bytes)?.params;
                let mut order = (0..params.len() as u32).collect::<Vec<_>>();
                let mut used = BTreeSet::new();
                let names = &arguments[env as usize - 1].keywords;
                for binding in names {
                    let Some(n) = params.iter().position(|p| p == &binding.1) else {
                        vacant.insert(Callee::Missing);
                        return Ok(());
                    };
                    if n < names[0].0 as usize
                        || !used.insert(n)
                        || binding.0 as usize >= order.len()
                    {
                        vacant.insert(Callee::Missing);
                        return Ok(());
                    }
                    order[binding.0 as usize] = n as u32;
                }
                permutations.insert((site, env), order);
            }
            let value = if members.contains(&target) {
                Callee::Internal(target)
            } else if let Some(known) = decoded.get(&target) {
                vacant.insert(Callee::Known(Arc::clone(known)));
                return Ok(());
            } else if let Some(known) = self.recent.get(&target) {
                Callee::Known(known.clone())
            } else {
                let mut stmt = c.prepare_cached(
                    "SELECT t.outputs FROM symbols_rows d
                     JOIN program_ir p ON p.file_id=d.file_id AND p.local_id=d.local_id
                     LEFT JOIN function_summary t ON t.id=d.id WHERE d.id=?1",
                )?;
                match stmt
                    .query_row([target], |r| r.get::<_, Option<Vec<u8>>>(0))
                    .optional()?
                {
                    Some(Some(bytes)) => Callee::Known(Arc::new(
                        Summary::decode(bytes.as_slice())
                            .map_err(|e| Error::caused_by("decode callee summary", e))?,
                    )),
                    Some(None) => Callee::Known(Arc::default()),
                    None => Callee::Missing,
                }
            };
            if let Callee::Known(s) = &value {
                decoded.insert(target, Arc::clone(s));
                limit = limit
                    .checked_sub(s.encoded_len() + s.effects.len() * 96)
                    .ok_or_else(|| {
                        Error::new(crate::ErrorKind::Limit, "call summary budget exhausted")
                    })?;
            }
            vacant.insert(value);
            Ok(())
        };
        if let Some(links) = &self.links {
            if let Some(sites) = links.get(&id) {
                for &(site, target) in sites {
                    bind(site, target)?;
                }
            }
        } else {
            let mut stmt=c.prepare_cached(&format!("SELECT f.start_byte-s.start_byte,e.target_id FROM symbols_rows s {EDGES} WHERE s.id=?1"))?;
            let mut rows = stmt.query([id])?;
            while let Some(row) = rows.next()? {
                bind(row.get(0)?, row.get(1)?)?;
            }
        }
        let mut constants = BTreeMap::new();
        for site in producers {
            if let Some(Callee::Known(value)) = out.get(&site)
                && !value.partial
                && !value.constant.is_empty()
            {
                constants.insert(site, value.constant.clone());
            }
        }
        for args in &mut arguments {
            for slot in args.producers.as_chunks::<2>().0 {
                if let Some(value) = constants.get(&slot[1]) {
                    args.known.push(crate::domain::program::predicate::Guard {
                        slot: slot[0],
                        mask: crate::domain::program::predicate::EQUAL,
                        value: value.clone(),
                        producer: None,
                    });
                }
            }
        }
        let callbacks = if with_callbacks {
            super::synchronized::callbacks(&out, &arguments)
        } else {
            BTreeMap::new()
        };
        Ok(Calls {
            sites: out,
            targets: super::synchronized::Targets {
                arguments,
                relays: relays.to_owned(),
                constants,
                permutations,
                callbacks,
            },
        })
    }
}
