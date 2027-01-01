// Purpose: Tabulate reachable input facts and their environment transformers at call boundaries.
// Pattern: IFDS summary composition and Salsa red-green memoization.
// Usage: The graph writer supplies the current site's resolved targets in dependency order.
// Related: crates/kodstar-core/src/application/analysis/graph.rs, crates/kodstar-core/src/application/analysis/graph/synchronized.rs.

use crate::domain::program::{Effect, Origin, Summary, Transfer};
use crate::{Error, Result};
use prost::Message;
use salsa::Setter;
use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    sync::Mutex,
};

#[derive(Clone, Debug, Eq, PartialEq, salsa::SalsaValue)]
pub(in crate::application) enum Callee {
    Internal(i64),
    Known(std::sync::Arc<Summary>),
    Missing,
}

pub(super) type Bindings = BTreeMap<u32, Callee>;
#[derive(Default, Clone, Debug, PartialEq, Eq, salsa::SalsaValue)]
pub(in crate::application) struct Calls {
    pub(super) sites: Bindings,
    pub(super) targets: super::synchronized::Targets,
}

pub(super) type Exports = Vec<(String, Transfer)>;

#[salsa::input]
struct Function {
    #[returns(ref)]
    terms: Exports,
    #[returns(ref)]
    calls: Calls,
}

#[salsa::tracked(returns(ref))]
fn specialize(db: &dyn salsa::Database, source: Function) -> Summary {
    tabulate(source.terms(db), source.calls(db))
}

pub(in crate::application) fn tabulate(terms: &[(String, Transfer)], calls: &Calls) -> Summary {
    let targets = &calls.targets;
    let mut summary = Summary::default();
    let mut budget = 1024 * 1024;
    'path: for (port, t) in terms {
        let Some(seed) = targets.seed(t) else {
            continue;
        };
        let mut frontier: smallvec::SmallVec<[Origin; 1]> = smallvec::smallvec![seed];
        for frame in &t.through {
            let Some(Callee::Known(target)) = calls.sites.get(&frame.site) else {
                summary.partial = true;
                continue 'path;
            };
            summary.partial |= target.partial;
            if frame.preserve {
                if !target.partial && target.overwritten.contains(&frame.port) {
                    continue 'path;
                }
                continue;
            }
            let mut next = smallvec::SmallVec::<[Origin; 1]>::new();
            for origin in &frontier {
                for effect in &target.effects {
                    for value in frame.resume(origin, effect, targets) {
                        let cost = 112
                            + value.field.len()
                            + value.produced.len()
                            + value.guards.len() * 64
                            + value.needs.len() * 8;
                        if cost > budget {
                            summary.partial = true;
                            break 'path;
                        }
                        budget -= cost;
                        next.push(value);
                    }
                }
            }
            if next.is_empty() {
                continue 'path;
            }
            if next.len() > 1 {
                next.sort_unstable();
                next.dedup();
            }
            frontier = next;
        }
        summary.effects.extend(
            frontier
                .into_iter()
                .map(|origin| Effect::exit(port, origin, &t.output)),
        );
    }
    for relay in &targets.relays {
        let Some(Callee::Known(callee)) = calls.sites.get(&relay.site) else {
            continue;
        };
        if relay.definite && !callee.partial {
            for port in &callee.overwritten {
                if let Some(key) = relay.port(port, targets) {
                    summary.effects.retain(|e| e.port != key);
                    summary.overwritten.push(key);
                }
            }
        }
        for effect in &callee.effects {
            if let Some(value) = relay.effect(effect, targets) {
                let cost = 128 + value.encoded_len();
                if cost > budget {
                    summary.partial = true;
                    break;
                }
                budget -= cost;
                summary.effects.push(value);
            }
        }
    }
    if summary.effects.len() > 1 {
        summary.effects.sort_unstable();
        summary.effects.dedup();
    }
    summary
}

#[derive(Default)]
struct State {
    db: salsa::DatabaseImpl,
    inputs: HashMap<i64, Function>,
    bytes: usize,
}

#[derive(Default)]
pub(in crate::application) struct Memo(Mutex<Option<State>>);
impl fmt::Debug for Memo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FunctionMemo")
    }
}

impl Memo {
    // A fresh graph has no prior revisions. Only changed summaries with
    // interprocedural dependencies enter the resident incremental arena.
    pub(super) fn update(&self, id: i64, terms: Exports, calls: Calls) -> Result<Summary> {
        let size = 256
            + terms
                .iter()
                .map(|(p, t)| p.len() + t.encoded_len() * 6 + 160)
                .sum::<usize>()
            + calls
                .targets
                .arguments
                .iter()
                .map(|a| a.encoded_len() * 6 + 96)
                .sum::<usize>()
            + calls
                .sites
                .values()
                .map(|v| match v {
                    Callee::Known(s) => 128 + s.encoded_len() * 6,
                    _ => 96,
                })
                .sum::<usize>();
        if size > 256 << 10 {
            return Ok(tabulate(&terms, &calls));
        }
        let mut state = self
            .0
            .lock()
            .map_err(|_| Error::operation("function query state unavailable"))?;
        if state
            .as_ref()
            .is_some_and(|s| s.bytes + size > 512 * 1024 || s.inputs.len() >= 256)
        {
            *state = None;
        }
        let State { db, inputs, bytes } = state.get_or_insert_with(State::default);
        let input = if let Some(&input) = inputs.get(&id) {
            let changed = input.terms(db) != &terms || input.calls(db) != &calls;
            if input.terms(db) != &terms {
                input.set_terms(db).to(terms);
            }
            if input.calls(db) != &calls {
                input.set_calls(db).to(calls);
            }
            if changed {
                *bytes += size;
            }
            input
        } else {
            *bytes += size;
            let input = Function::new(db, terms, calls);
            inputs.insert(id, input);
            input
        };
        Ok(specialize(db, input).clone())
    }
}
