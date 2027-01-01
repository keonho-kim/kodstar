// Purpose: Saturate recursive calls from their live seeds, matching every continuation exactly once.
// Pattern: Semi-naive worklist with a reverse index of suspended continuations.
// Usage: graph::refresh supplies one strongly connected component in dependency order.
// Related: crates/kodstar-core/src/application/analysis/graph/rules.rs, crates/kodstar-core/src/application/analysis/graph/synchronized.rs.

use super::rules::{Callee, Calls, Exports};
use crate::{
    Cancellation, Result,
    domain::program::{Effect, Origin, Summary},
};
use prost::Message;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

type Function = (i64, bool, Exports, Calls, Vec<String>);
type Continuation = (usize, usize, usize, Origin);

#[derive(Default)]
struct State {
    // A new waiter sees the published prefix. Only later deltas resume it.
    waiting: BTreeSet<Continuation>,
    seen: BTreeSet<Effect>,
    callers: BTreeSet<usize>,
    partial: bool,
}
enum Delta {
    Enter(Continuation),
    Publish(usize, Effect),
}

// Field-growing cycles can describe infinitely many concrete projections.
// Charge the same logical work for the same inputs across fresh and incremental
// passes. Exhaustion propagates to callers through the flow_partial contract.
struct Work {
    queue: VecDeque<Delta>,
    exhausted: Vec<bool>,
    remaining: Vec<usize>,
    bytes: usize,
}
impl Work {
    fn new(n: usize) -> Self {
        Self {
            queue: VecDeque::new(),
            exhausted: vec![false; n],
            remaining: vec![1 << 20; n],
            bytes: 8 << 20,
        }
    }
    fn enter(&mut self, owner: usize, row: usize, at: usize, value: Origin) {
        let cost = 192 + value.encoded_len() + value.guards.len() * 48;
        self.push(owner, cost, Delta::Enter((owner, row, at, value)));
    }
    fn publish(&mut self, owner: usize, effect: Effect) {
        let cost = 256 + effect.encoded_len() + effect.origin.guards.len() * 48;
        self.push(owner, cost, Delta::Publish(owner, effect));
    }
    fn push(&mut self, owner: usize, cost: usize, delta: Delta) {
        if self.exhausted[owner] || cost > self.remaining[owner] || cost > self.bytes {
            self.exhausted[owner] = true;
            return;
        }
        self.bytes -= cost;
        self.remaining[owner] -= cost;
        self.queue.push_back(delta);
    }
}

pub(super) fn solve(
    mut group: Vec<Function>,
    cancel: &Cancellation,
) -> Result<BTreeMap<i64, Summary>> {
    let ids = group
        .iter()
        .enumerate()
        .map(|(i, f)| (f.0, i))
        .collect::<BTreeMap<_, _>>();
    let mut states: Vec<_> = group
        .iter()
        .map(|f| State {
            partial: f.1,
            ..Default::default()
        })
        .collect();
    let mut work = Work::new(group.len());
    let mut relays = vec![Vec::new(); group.len()];
    for (owner, (_, _, terms, calls, _)) in group.iter().enumerate() {
        cancel.check()?;
        for (row, (_, term)) in terms.iter().enumerate() {
            if let Some(seed) = calls.targets.seed(term) {
                work.enter(owner, row, 0, seed);
            }
        }
        for relay in &calls.targets.relays {
            match calls.sites.get(&relay.site) {
                Some(Callee::Internal(id)) => {
                    relays[ids[id]].push((owner, *relay));
                    states[ids[id]].callers.insert(owner);
                }
                Some(Callee::Known(target)) => {
                    states[owner].partial |= target.partial;
                    for e in &target.effects {
                        if let Some(value) = relay.effect(e, &calls.targets) {
                            work.publish(owner, value);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    while let Some(delta) = work.queue.pop_front() {
        cancel.check()?;
        match delta {
            Delta::Enter((owner, row, mut at, origin)) => {
                let (_, _, terms, calls, _) = &group[owner];
                let (port, term) = &terms[row];
                while let Some(frame) = term.through.get(at).filter(|f| f.preserve) {
                    let killed = match calls.sites.get(&frame.site) {
                        Some(Callee::Internal(id)) => {
                            let f = &group[ids[id]];
                            !f.1 && f.4.contains(&frame.port)
                        }
                        Some(Callee::Known(s)) => !s.partial && s.overwritten.contains(&frame.port),
                        _ => false,
                    };
                    if killed {
                        break;
                    }
                    at += 1;
                }
                let Some(frame) = term.through.get(at) else {
                    let effect = Effect::exit(port, origin, &term.output);
                    work.publish(owner, effect);
                    continue;
                };
                if frame.preserve {
                    continue;
                }
                let mut resume = |actual: &Origin, effect: &Effect| {
                    for next in frame.resume(actual, effect, &calls.targets) {
                        work.enter(owner, row, at + 1, next);
                    }
                };
                match calls.sites.get(&frame.site) {
                    Some(Callee::Internal(id)) => {
                        let target = &mut states[ids[id]];
                        target.callers.insert(owner);
                        if target.waiting.insert((owner, row, at, origin.clone())) {
                            for effect in &target.seen {
                                resume(&origin, effect);
                            }
                        }
                    }
                    Some(Callee::Known(s)) => {
                        for effect in &s.effects {
                            resume(&origin, effect);
                        }
                        states[owner].partial |= s.partial;
                    }
                    _ => states[owner].partial = true,
                }
            }
            Delta::Publish(index, effect) => {
                let state = &mut states[index];
                if !state.seen.insert(effect.clone()) {
                    continue;
                }
                for &(owner, relay) in &relays[index] {
                    if let Some(value) = relay.effect(&effect, &group[owner].3.targets) {
                        work.publish(owner, value);
                    }
                }
                for (owner, row, at, origin) in &state.waiting {
                    let (_, _, terms, calls, _) = &group[*owner];
                    let frame = &terms[*row].1.through[*at];
                    for next in frame.resume(origin, &effect, &calls.targets) {
                        work.enter(*owner, *row, *at + 1, next);
                    }
                }
            }
        }
    }
    for (s, cut) in states.iter_mut().zip(work.exhausted) {
        s.partial |= cut;
    }
    let mut dirty = states
        .iter()
        .enumerate()
        .filter_map(|(i, s)| s.partial.then_some(i))
        .collect::<Vec<_>>();
    while let Some(i) = dirty.pop() {
        for caller in std::mem::take(&mut states[i].callers) {
            if !states[caller].partial {
                states[caller].partial = true;
                dirty.push(caller);
            }
        }
    }
    Ok(group
        .drain(..)
        .zip(states)
        .map(|((id, _, _, _, overwritten), s)| {
            (
                id,
                Summary {
                    effects: s.seen.into_iter().collect(),
                    partial: s.partial,
                    overwritten,
                    ..Default::default()
                },
            )
        })
        .collect())
}
