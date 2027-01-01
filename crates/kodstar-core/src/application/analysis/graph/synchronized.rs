// Purpose: Match a call continuation and a field path against a callee summary.
// Pattern: Synchronized pushdown summary application.
// Usage: Acyclic tabulation, recursive Datalog joins and displayed writes use the same transition.
// Related: crates/kodstar-core/src/domain/program.rs, crates/kodstar-core/src/application/analysis/graph/fixed_point.rs.

use super::rules::{Bindings, Callee};
use crate::domain::program::{Callback, Effect, Frame, Origin};
use std::collections::BTreeMap;

#[derive(Clone, Default, Debug, Hash, PartialEq, Eq, salsa::SalsaValue)]
pub(in crate::application) struct Targets {
    pub constants: BTreeMap<u32, Vec<u8>>,
    pub relays: Vec<crate::domain::program::Relay>,
    pub arguments: Vec<crate::domain::program::Arguments>,
    /// Named argument offsets are resolved against the target declaration, never the call order.
    pub permutations: BTreeMap<(u32, u32), Vec<u32>>,
    pub callbacks: BTreeMap<u32, Vec<Origin>>,
}

/// Callback references are separate facts at the argument byte position.
/// They contribute only if a unique, complete function summary proves them.
pub(super) fn callbacks(
    calls: &Bindings,
    args: &[crate::domain::program::Arguments],
) -> BTreeMap<u32, Vec<Origin>> {
    args.iter()
        .flat_map(|a| a.references.as_chunks::<2>().0.iter().map(|p| p[1]))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .filter_map(|site| {
            let target = calls.get(&site)?;
            let Callee::Known(summary) = target else {
                return None;
            };
            if summary.partial || summary.effects.iter().any(|e| !e.origin.needs.is_empty()) {
                return None;
            }
            Some((
                site,
                summary
                    .effects
                    .iter()
                    .filter(|e| e.port.is_empty())
                    .map(|e| e.origin.clone())
                    .collect(),
            ))
        })
        .collect()
}

impl Frame {
    /// A higher-order parameter supplies another field stack. Each distinct
    /// callback projection is a separate continuation, even on a recursive edge.
    pub(super) fn resume<'a>(
        &'a self,
        actual: &'a Origin,
        callee: &'a Effect,
        targets: &'a Targets,
    ) -> impl Iterator<Item = Origin> + 'a {
        let projections = if let [need] = callee.origin.needs.as_slice()
            && let Some(env) = self
                .environment
                .checked_sub(1)
                .and_then(|i| targets.arguments.get(i as usize))
            && let Some(pair) = env.references.as_chunks::<2>().0.iter().find(|p| {
                targets
                    .permutations
                    .get(&(self.site, self.environment))
                    .and_then(|order| order.get(p[0] as usize))
                    .copied()
                    .unwrap_or(p[0])
                    == need.parameter
            })
            && let Some(exits) = targets.callbacks.get(&pair[1])
        {
            Some((need.argument, exits))
        } else {
            None
        };
        let plain = if projections.is_none() {
            self.step(actual, callee, targets)
        } else {
            None
        };
        plain
            .into_iter()
            .chain(projections.into_iter().flat_map(move |(arg, exits)| {
                exits.iter().filter_map(move |exit| {
                    if exit.slot != arg {
                        return None;
                    }
                    let mut specialized = callee.clone();
                    specialized.origin.needs.clear();
                    append(&mut specialized.origin.field, &exit.field);
                    append(&mut specialized.origin.produced, &exit.produced);
                    self.step(actual, &specialized, targets)
                })
            }))
    }

    /// Pop the call at its registered return port. A supplied object field
    /// must be a prefix of the requested load, on segment boundaries.
    fn step(&self, actual: &Origin, callee: &Effect, targets: &Targets) -> Option<Origin> {
        let order = targets.permutations.get(&(self.site, self.environment));
        let actual_slot = |n: u32| {
            order
                .and_then(|list| list.get(n as usize))
                .copied()
                .unwrap_or(n)
        };
        let field = if self.port.ends_with('.') {
            let suffix = callee.port.strip_prefix(&self.port)?;
            if suffix == "*" {
                return None;
            }
            suffix
        } else {
            if self.port != callee.port {
                return None;
            }
            ""
        };
        if actual_slot(self.slot) != callee.origin.slot {
            return None;
        }
        let empty = crate::domain::program::Arguments::default();
        let args = if self.environment == 0 {
            &empty
        } else {
            targets.arguments.get(self.environment as usize - 1)?
        };
        // The call transition and field transition share a continuation.
        // Cancel matching prefixes, leaving either a pending read or a store.
        // A sibling field can never satisfy the outstanding projection.
        let need = &callee.origin.field;
        if self.supplied.is_empty()
            && args
                .masked
                .iter()
                .any(|m| m.0 == self.slot && prefix(need, &m.1).is_some())
        {
            return None;
        }
        let mut result = actual.clone();
        let mut supplied = self.supplied.clone();
        append(&mut supplied, &actual.produced);
        let pending = if let Some(read) = prefix(need, &supplied) {
            append(&mut result.field, read);
            ""
        } else {
            prefix(&supplied, need)?
        };
        result.produced = field.to_owned();
        append(&mut result.produced, &callee.origin.produced);
        append(&mut result.produced, pending);
        if !self.load.is_empty() {
            if let Some(read) = prefix(&self.load, &result.produced) {
                append(&mut result.field, read);
                result.produced.clear();
            } else {
                result.produced = prefix(&result.produced, &self.load)?.to_owned();
            }
        }
        for guard in &callee.origin.guards {
            if args.known.iter().any(|k| {
                if actual_slot(k.slot) != guard.slot {
                    return false;
                }
                let mut test = guard.clone();
                test.slot = k.slot;
                test.conflicts(k)
            }) {
                return None;
            }
            if let Some(pair) = args
                .forwarded
                .as_chunks::<2>()
                .0
                .iter()
                .find(|p| p[0].checked_sub(1).map(actual_slot) == Some(guard.slot))
            {
                let mut translated = guard.clone();
                translated.slot = pair[1].checked_sub(1)?;
                if result.guards.iter().any(|p| p.conflicts(&translated)) {
                    return None;
                }
                if let Err(at) = result.guards.binary_search(&translated) {
                    result.guards.insert(at, translated);
                }
            }
        }
        for need in &callee.origin.needs {
            if let Some(callback) = args
                .inline
                .iter()
                .find(|c| actual_slot(c.position) == need.parameter)
            {
                if !callback.inputs.contains(&need.argument) {
                    return None;
                }
                continue;
            }
            if let Some(binding) = args
                .references
                .as_chunks::<2>()
                .0
                .iter()
                .find(|v| actual_slot(v[0]) == need.parameter)
                && let Some(slots) = targets.callbacks.get(&binding[1])
            {
                if !slots.iter().any(|s| s.slot == need.argument) {
                    return None;
                }
                continue;
            }
            let parameter = args
                .forwarded
                .as_chunks::<2>()
                .0
                .iter()
                .find(|v| v[0].checked_sub(1).map(actual_slot) == Some(need.parameter))
                .and_then(|v| v[1].checked_sub(1))
                .unwrap_or(u32::MAX);
            let constraint = Callback {
                parameter,
                argument: need.argument,
            };
            if let Err(at) = result.needs.binary_search(&constraint) {
                result.needs.insert(at, constraint);
            }
        }
        Some(result)
    }
}

fn prefix<'a>(path: &'a str, head: &str) -> Option<&'a str> {
    if head.is_empty() {
        return Some(path);
    }
    let tail = path.strip_prefix(head)?;
    if tail.is_empty() {
        Some("")
    } else {
        tail.strip_prefix('.')
    }
}

fn append(path: &mut String, part: &str) {
    if !part.is_empty() {
        if !path.is_empty() {
            path.push('.');
        }
        path.push_str(part);
    }
}

impl Effect {
    pub(super) fn exit(port: &str, mut origin: Origin, field: &str) -> Self {
        if !field.is_empty() {
            let mut projected = field.to_owned();
            append(&mut projected, &origin.produced);
            origin.produced = projected;
        }
        Self {
            port: port.to_owned(),
            origin,
        }
    }
}

impl crate::domain::program::Relay {
    fn remap(&self, slot: u32, targets: &Targets) -> Option<u32> {
        let env = targets
            .arguments
            .get(self.environment.checked_sub(1)? as usize)?;
        let perm = targets.permutations.get(&(self.site, self.environment));
        env.forwarded.as_chunks::<2>().0.iter().find_map(|pair| {
            let index = pair[0].checked_sub(1)?;
            let key = perm
                .and_then(|order| order.get(index as usize))
                .copied()
                .unwrap_or(index);
            (key == slot).then(|| pair[1].checked_sub(1)).flatten()
        })
    }

    pub(super) fn port(&self, port: &str, targets: &Targets) -> Option<String> {
        let (id, path) = port.split_once('.')?;
        let mapped = self.remap(id.parse().ok()?, targets)?;
        Some(format!("{mapped}.{path}"))
    }
    pub(super) fn effect(&self, callee: &Effect, targets: &Targets) -> Option<Effect> {
        let port = self.port(&callee.port, targets)?;
        let actual = Origin {
            slot: self.remap(callee.origin.slot, targets)?,
            ..Default::default()
        };
        let slot = targets
            .permutations
            .get(&(self.site, self.environment))
            .and_then(|order| order.iter().position(|i| *i == callee.origin.slot))
            .map_or(callee.origin.slot, |i| i as u32);
        let frame = Frame {
            site: self.site,
            port: callee.port.clone(),
            slot,
            environment: self.environment,
            ..Default::default()
        };
        let origin = frame.step(&actual, callee, targets)?;
        Some(Effect { port, origin })
    }
}

impl Targets {
    /// Test predicates over callee exit constants before publishing a caller
    /// summary. A site offset has meaning only within its declaring procedure.
    pub(super) fn seed(&self, t: &crate::domain::program::Transfer) -> Option<Origin> {
        use crate::domain::program::predicate::EQUAL;
        let mut origin = Origin {
            slot: t.input,
            field: t.field.clone(),
            needs: t.needs.clone(),
            ..Default::default()
        };
        for g in &t.guards {
            if let Some(id) = g.producer {
                if let Some(value) = self.constants.get(&id) {
                    let mut actual = g.clone();
                    actual.value.clone_from(value);
                    actual.mask = EQUAL;
                    if actual.conflicts(g) {
                        return None;
                    }
                }
            } else {
                origin.guards.push(g.clone());
            }
        }
        Some(origin)
    }
}
