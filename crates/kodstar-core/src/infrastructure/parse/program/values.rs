// Purpose: Tabulate reachable values at program points and synchronize fields with call sites.
// Pattern: Forward worklist with strong updates on unique destinations.
// Usage: Cfg::values computes conditional formal-to-return transfers before linking.
// Related: crates/kodstar-core/src/domain/program.rs, crates/kodstar-core/src/infrastructure/parse/program.rs.

mod arguments;
mod closures;
mod conditions;
mod heap;
mod transfers;
use super::{Cfg, Node, NodeIndex, Op, Program, parameter, text};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::Result,
    program::{Store, Transfer},
};
use fixedbitset::FixedBitSet;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

type Values = BTreeSet<Transfer>;
#[derive(Default, Clone, PartialEq)]
struct State {
    constants: super::constants::Environment,
    producers: BTreeMap<String, u32>,
    closures: BTreeMap<String, std::ops::Range<usize>>,
    transformed: BTreeSet<String>,
    fields: bool,
    guards: BTreeSet<crate::domain::program::predicate::Guard>,
    writes: BTreeMap<(String, u32, u32, bool), Values>,
    definite: BTreeSet<String>,
    called: BTreeSet<u32>,
    values: BTreeMap<String, Values>,
    pointers: BTreeMap<String, BTreeSet<String>>,
    functions: BTreeMap<String, smol_str::SmolStr>,
}
impl State {
    fn cost(&self) -> usize {
        self.values
            .values()
            .chain(self.writes.values())
            .map(|values| 128 + values.iter().map(Transfer::cost).sum::<usize>())
            .sum::<usize>()
            + self
                .pointers
                .values()
                .map(|v| 128 + v.iter().map(|p| p.len() + 64).sum::<usize>())
                .sum::<usize>()
            + (self.transformed.len()
                + self.functions.len()
                + self.closures.len()
                + self.producers.len())
                * 80
            + self.guards.len() * 64
    }

    fn merge(&mut self, other: &Self) -> bool {
        let mut changed = self.constants.join(&other.constants);
        let original = self.producers.len();
        self.producers
            .retain(|name, site| other.producers.get(name) == Some(site));
        changed |= self.producers.len() != original;
        let retained = self.closures.len();
        self.closures
            .retain(|n, r| other.closures.get(n) == Some(r));
        changed |= retained != self.closures.len();
        let retained = self.functions.len();
        self.functions
            .retain(|name, address| other.functions.get(name) == Some(address));
        changed |= retained != self.functions.len();
        self.fields |= other.fields;
        for name in &other.transformed {
            changed |= self.transformed.insert(name.clone());
        }
        let (written, called) = (self.definite.len(), self.called.len());
        self.definite.retain(|v| other.definite.contains(v));
        self.called.retain(|v| other.called.contains(v));
        changed |= written != self.definite.len() || called != self.called.len();
        for (key, terms) in &other.writes {
            let entry = self.writes.entry(key.clone()).or_default();
            let before = entry.len();
            entry.extend(terms.iter().cloned());
            changed |= before != entry.len();
        }
        for (name, set) in &other.values {
            let here = self.values.entry(name.clone()).or_default();
            if here == set {
                continue;
            }
            if !self.guards.is_empty() || !other.guards.is_empty() {
                // Old facts reaching a join only on the bypass edge still
                // carry that predicate. Losing it reintroduces a killed value.
                let mut merged = Values::new();
                for (values, guards) in [(&*here, &self.guards), (set, &other.guards)] {
                    for mut term in values.iter().cloned() {
                        term.guards.extend(guards.iter().cloned());
                        term.guards.sort_unstable();
                        term.guards.dedup();
                        merged.insert(term);
                    }
                }
                if *here != merged {
                    *here = merged;
                    changed = true;
                }
            } else {
                let before = here.len();
                here.extend(set.iter().cloned());
                changed |= before != here.len();
            }
        }
        let old = self.guards.len();
        self.guards.retain(|v| other.guards.contains(v));
        changed |= self.guards.len() != old;
        for (ptr, targets) in &other.pointers {
            let here = self.pointers.entry(ptr.clone()).or_default();
            let before = here.len();
            here.extend(targets.iter().cloned());
            changed |= before != here.len();
        }
        changed
    }
}

struct Evaluation<'a> {
    source: &'a [u8],
    base: usize,
    partial: bool,
    fuel: usize,
    bytes: usize,
    field_reads: bool,
    arguments: Vec<crate::domain::program::Arguments>,
    relays: BTreeSet<(u32, u32)>,
    addresses: BTreeMap<usize, Option<smol_str::SmolStr>>,
    shared_objects: bool,
    language: crate::Language,
}

impl Cfg<'_> {
    pub(super) fn values(
        &self,
        entry: NodeIndex,
        base: usize,
        context: &mut super::super::Context,
        (shared_objects, pointers): (bool, Vec<String>),
        ir: &mut Program,
        cancel: &Cancellation,
    ) -> Result<()> {
        let source = self.source;
        let mut eval = Evaluation {
            addresses: BTreeMap::new(),
            source,
            base,
            partial: false,
            fuel: 65536,
            bytes: 2 << 20,
            arguments: Vec::new(),
            relays: BTreeSet::new(),
            field_reads: self.nodes.node_weights().any(|(_, op)| {
                let n = match op {
                    Op::Return(Some(n)) | Op::Assign(_, n) => n,
                    _ => return false,
                };
                let bytes = &source[n.byte_range()];
                memchr::memchr2(b'.', b'>', bytes).is_some()
            }),
            shared_objects,
            language: self.language,
        };
        let mut initial = State::default();
        for name in pointers {
            initial
                .pointers
                .insert(name.clone(), BTreeSet::from([format!("*{name}")]));
        }
        for (index, name) in ir.params.iter().enumerate() {
            if !name.is_empty() {
                initial.values.insert(
                    if self.language == crate::Language::CommonLisp {
                        crate::domain::resolve::lisp::key(name)
                    } else {
                        name.clone()
                    },
                    BTreeSet::from([Transfer {
                        input: index as u32,
                        field: String::new(),
                        through: Vec::new(),
                        guards: Vec::new(),
                        ..Default::default()
                    }]),
                );
            }
        }
        // The zero input fact carries constants even when no source parameter
        // reaches the exit. A forwarding call is linked after its callee.
        if self.nodes.node_count() == 2
            && let Op::Return(Some(ret)) = self.nodes[entry].1
        {
            if let Some(value) = initial.constants.evaluate(ret, source, 0) {
                ir.constant = value.guard(0).value;
            } else {
                ir.producer = initial.producer(ret, source, base);
            }
        }
        // A single transfer with only an exit cannot participate in a join.
        // Execute it against the same entry facts without allocating a worklist.
        if self.nodes.node_count() == 2
            && let Op::Return(Some(value)) = self.nodes[entry].1
        {
            ir.returns = eval.result(value, &mut initial, 0).into_iter().collect();
            ir.arguments = eval.arguments;
            ir.partial |= eval.partial || eval.bytes == 0;
            return Ok(());
        }
        let mut inputs = vec![None; self.nodes.node_count()];
        inputs[entry.index()] = Some(initial);
        let mut pending = VecDeque::from([entry]);
        let mut queued = FixedBitSet::with_capacity(inputs.len());
        let mut result = Values::new();
        let mut work = 0;
        let mut returned = false;
        while let Some(n) = pending.pop_front() {
            cancel.check()?;
            queued.set(n.index(), false);
            // Only joins need a retained state. Straight-line blocks transfer
            // ownership, including all field and points-to sets, to their successor.
            let retained = n == entry
                || self
                    .nodes
                    .neighbors_directed(n, petgraph::Incoming)
                    .nth(1)
                    .is_some();
            let incoming = &mut inputs[n.index()];
            let Some(mut s) = (if retained {
                incoming.clone()
            } else {
                incoming.take()
            }) else {
                continue;
            };
            if n == self.exit {
                // Externally visible pointees carry the last callee's effect across
                // a wrapper, including the old value when its write is conditional.
                ir.relays = eval
                    .relays
                    .iter()
                    .map(|&(site, environment)| crate::domain::program::Relay {
                        site,
                        environment,
                        definite: s.called.contains(&site),
                    })
                    .collect();
                let mut guaranteed = s.definite.clone();
                let mut outputs = BTreeMap::new();
                for Store(_, name, _) in &ir.stores {
                    if let Some(port) = ir.port(name)
                        && let Some(v) = s
                            .values
                            .get(name)
                            .or_else(|| s.values.get(name.trim_start_matches('*')))
                    {
                        outputs.insert(port, v.iter().cloned().collect());
                    }
                }
                s.forward_pointees(ir, &mut outputs, &mut guaranteed, &mut eval);
                ir.overwritten = guaranteed.into_iter().collect();
                ir.exit_stores = outputs
                    .into_iter()
                    .map(|(port, terms)| Store(0, port, terms))
                    .collect();
                continue;
            }
            let (line, op) = self.nodes[n];
            match op {
                Op::Return(Some(ret)) => {
                    let value = s
                        .constants
                        .evaluate(ret, source, 0)
                        .map(|v| v.guard(0).value)
                        .unwrap_or_default();
                    let producer = s.producer(ret, source, base);
                    if !returned {
                        ir.constant = value;
                        ir.producer = producer;
                    } else if ir.constant != value || ir.producer != producer {
                        ir.constant.clear();
                        ir.producer = None;
                    }
                    returned = true;
                    for mut term in eval.result(ret, &mut s, 0) {
                        term.guards.extend(s.guards.iter().cloned());
                        term.guards.sort_unstable();
                        term.guards.dedup();
                        result.insert(term);
                    }
                }
                Op::Call(call) => eval.effects(call, &mut s),
                Op::Assign(left, right) => eval.assign(left, right, &mut s, ir, line),
                _ => {}
            }
            work += s.values.values().map(|v| v.len() + 1).sum::<usize>();
            if eval.bytes == 0
                || work > 32768
                || ir.stores.len() > 4096
                || result.len() > 4096
                || eval.fuel == 0
            {
                eval.partial = true;
                break;
            }
            let choice = match op {
                Op::Branch(Some((condition, yes))) => {
                    match s.constants.evaluate(condition, source, 0) {
                        Some(super::constants::Constant::Bool(value)) => Some((yes, value)),
                        _ => None,
                    }
                }
                _ => None,
            };
            let guard = if let Op::Branch(Some((condition, yes))) = op
                && choice.is_none()
            {
                s.predicate(condition, source, base).map(|g| (yes, g))
            } else {
                None
            };
            let allowed =
                |target: &NodeIndex| choice.is_none_or(|(yes, value)| (*target == yes) == value);
            let mut successors = self.nodes.neighbors(n).filter(allowed);
            let Some(first) = successors.next() else {
                continue;
            };
            if guard.is_none() && successors.next().is_none() && inputs[first.index()].is_none() {
                inputs[first.index()] = Some(s);
                if !queued.put(first.index()) {
                    pending.push_back(first);
                }
                continue;
            }
            for next in self.nodes.neighbors(n).filter(allowed) {
                let target = &mut inputs[next.index()];
                let cost = s.cost();
                if cost > eval.bytes {
                    eval.bytes = 0;
                    eval.partial = true;
                    break;
                }
                eval.bytes -= cost;
                let mut edge = s.clone();
                if let Some((yes, mut sign)) = guard.clone() {
                    if next != yes {
                        sign.mask ^= 7;
                    }
                    if s.guards.iter().any(|p| p.conflicts(&sign)) {
                        continue;
                    }
                    edge.guards.insert(sign);
                }
                let changed = if let Some(state) = target {
                    state.merge(&edge)
                } else {
                    *target = Some(edge);
                    true
                };
                if changed && !queued.put(next.index()) {
                    pending.push_back(next);
                }
            }
        }
        if self
            .nodes
            .neighbors_directed(self.exit, petgraph::Incoming)
            .any(|p| !matches!(self.nodes[p].1, Op::Return(Some(_))))
        {
            ir.constant.clear();
            ir.producer = None;
        }
        ir.stores.sort_unstable();
        ir.stores.dedup();
        ir.partial |= eval.partial;
        if !ir.partial && !eval.addresses.is_empty() {
            context.function_addresses = Some(std::sync::Arc::new(
                eval.addresses
                    .into_iter()
                    .filter_map(|(site, target)| Some((site, target?)))
                    .collect(),
            ));
        }
        ir.arguments = eval.arguments;
        ir.returns = result.into_iter().collect();
        Ok(())
    }
}
