// Purpose: Translate reads, actual argument fields and side effects into matched call frames.
// Pattern: Symbolic transfer functions.
// Usage: Evaluation invokes these transfers from the CFG worklist.
// Related: crates/kodstar-core/src/infrastructure/parse/program/values.rs, crates/kodstar-core/src/domain/program.rs.

use super::{Evaluation, Node, State, Values, text};
use crate::domain::program::{Frame, Transfer};
impl Evaluation<'_> {
    // A later visit through another CFG predecessor can withdraw a
    // previously plausible function address. Never publish the first hit.
    fn observe_address(&mut self, callee: Node<'_>, s: &State) {
        if s.functions.is_empty() && self.addresses.is_empty() {
            return;
        }
        let at = callee.start_byte();
        let key = text(callee, self.source).trim_matches(['(', ')', '*', ' ']);
        let target = s.functions.get(key);
        if let Some(existing) = self.addresses.get_mut(&at) {
            if existing.as_ref() != target {
                *existing = None;
            }
        } else if let Some(value) = target {
            self.addresses.insert(at, Some(value.clone()));
        }
    }
    pub(super) fn read(&mut self, n: Node<'_>, s: &State, depth: u8) -> Values {
        if self.fuel == 0 || depth > 32 {
            self.partial = true;
            return Values::new();
        }
        self.fuel -= 1;
        if s.writes.is_empty()
            && matches!(
                n.kind(),
                "identifier" | "simple_identifier" | "var" | "variable_name"
            )
        {
            return s
                .values
                .get(text(n, self.source))
                .cloned()
                .unwrap_or_default();
        }
        let mut out = Values::new();
        match n.kind() {
            "identifier"
            | "subscript_expression"
            | "subscript"
            | "index_expression"
            | "sym_lit"
            | "var"
            | "navigation_expression"
            | "member_access_expression_with_pointer"
            | "member_access"
            | "member_access_expression_unsafe"
            | "simple_identifier"
            | "variable_name"
            | "member_expression"
            | "member_access_expression"
            | "attribute"
            | "selector_expression"
            | "field_access"
            | "field_expression"
            | "pointer_expression"
            | "reference_expression" => {
                if matches!(
                    n.kind(),
                    "attribute" | "member_expression" | "field_access" | "member_access_expression"
                ) && let Some(base) = n
                    .child_by_field_name("object")
                    .or_else(|| n.child_by_field_name("expression"))
                    && matches!(
                        base.kind(),
                        "call" | "call_expression" | "invocation_expression" | "method_invocation"
                    )
                    && let Some(member) = n.named_child(1)
                {
                    let name = text(member, self.source);
                    for mut v in self.read(base, s, depth + 1) {
                        if let Some(frame) = v.through.last_mut() {
                            frame.load = name.to_owned();
                            out.insert(v);
                        } else {
                            self.partial = true;
                        }
                    }
                    return out;
                }
                let locations = self.locations(n, s);
                if locations.is_empty() {
                    self.partial = true
                }
                for path in locations {
                    let (base, field) = path.split_once('.').unwrap_or((&path, "*"));
                    if let Some(v) = s
                        .values
                        .get(&path)
                        .or_else(|| path.strip_prefix('*').and_then(|n| s.values.get(n)))
                    {
                        out.extend(v.iter().cloned())
                    } else if let Some((root, field)) = path.split_once('.')
                        && let Some(v) = s.values.get(root).or_else(|| {
                            let raw = text(n, self.source);
                            let head = raw.split(['.', '[']).next()?;
                            root.strip_prefix('*')
                                .and_then(|p| s.values.get(p))
                                .or_else(|| s.values.get(head))
                        })
                    {
                        for mut term in v.iter().cloned() {
                            if term.field.len() + field.len() > 1024 {
                                self.partial = true;
                                continue;
                            }
                            let pending = if let Some(frame) = term.through.last_mut() {
                                &mut frame.load
                            } else {
                                &mut term.field
                            };
                            if !pending.is_empty() {
                                pending.push('.');
                            }
                            pending.push_str(field);
                            out.insert(term);
                        }
                    }
                    if !s.writes.is_empty() && !text(n, self.source).starts_with('&') {
                        self.project_writes(s, base, field, &mut out);
                    }
                }
            }
            "call"
            | "call_expression"
            | "method_invocation"
            | "invocation_expression"
            | "function_call_expression"
            | "member_call_expression"
            | "scoped_call_expression"
            | "list_lit" => {
                let Some(call) = super::super::frontend::call(n, self.source) else {
                    self.partial = true;
                    return out;
                };
                self.observe_address(call.callee, s);
                let offset = (super::super::super::call_expressions::site(call.callee).start_byte()
                    - self.base) as u32;
                if let Some(closure) = s.closure(call.callee, self.source) {
                    return self.invoke(closure, &call.args, s, depth + 1);
                }
                let formal = s.formal(text(call.callee, self.source));
                let mut args = call.args;
                let Some(environment) = self.environment(&mut args, s) else {
                    self.partial = true;
                    return out;
                };
                for (i, arg) in args.into_iter().enumerate() {
                    let arguments = if matches!(
                        arg.kind(),
                        "object" | "dictionary" | "list" | "array" | "tuple"
                    ) {
                        let cost = s.cost();
                        if self.bytes <= cost {
                            self.partial = true;
                            return out;
                        }
                        self.bytes -= cost;
                        self.result(arg, &mut s.clone(), depth + 1)
                    } else if s.closure(arg, self.source).is_some() {
                        Values::new()
                    } else {
                        self.read(arg, s, depth + 1)
                    };
                    let mut projected = Vec::new();
                    if s.fields || !s.writes.is_empty() {
                        for root in self.roots(arg, s) {
                            let prefix = format!("{root}.");
                            let mut matched = false;
                            for (name, values) in s.values.range(prefix.clone()..) {
                                let Some(field) = name.strip_prefix(&prefix) else {
                                    break;
                                };
                                let mut current = values.clone();
                                self.project_writes(s, &root, field, &mut current);
                                projected.push((field, current));
                                matched = true;
                            }
                            if !matched && !s.writes.is_empty() {
                                let mut pending = Values::new();
                                self.project_writes(s, &root, "", &mut pending);
                                projected.push(("", pending));
                            }
                        }
                    }
                    let mut forward = |mut term: Transfer, field: &str| -> bool {
                        if let Some(parameter) = formal {
                            let need = crate::domain::program::Callback {
                                parameter,
                                argument: i as u32,
                            };
                            if let Err(at) = term.needs.binary_search(&need) {
                                term.needs.insert(at, need);
                            }
                            out.insert(term);
                            return true;
                        }
                        // A loop can revisit the same edge. Do not confuse that
                        // with nesting two different calls of one function.
                        if out.len() >= 1024 || term.through.len() >= 256 {
                            return false;
                        }
                        if term.through.iter().any(|f| f.site == offset) {
                            return true;
                        }
                        let cost = term.cost() + 80 + field.len();
                        self.bytes = self.bytes.saturating_sub(cost);
                        if self.bytes == 0 {
                            return false;
                        }
                        term.through.push(Frame {
                            site: offset,
                            slot: i as u32,
                            supplied: field.to_owned(),
                            port: String::new(),
                            preserve: false,
                            environment,
                            load: String::new(),
                        });
                        out.insert(term);
                        true
                    };
                    for mut term in arguments {
                        let field = std::mem::take(&mut term.output);
                        if !forward(term, &field) {
                            self.partial = true;
                        }
                    }
                    // At this site only, match an actual field store with
                    // the callee's formal field load. Never union sibling fields.
                    for (field, values) in projected {
                        for term in values {
                            if !forward(term, field) {
                                self.partial = true;
                                break;
                            }
                        }
                    }
                }
            }
            "lambda"
            | "arrow_function"
            | "closure_expression"
            | "function_expression"
            | "await_expression" => {
                self.partial = true;
            }
            "string" | "string_literal" | "char_literal" | "number" | "integer"
            | "integer_literal" => {}
            _ => {
                for child in n.named_children(&mut n.walk()) {
                    out.extend(self.read(child, s, depth + 1));
                    if out.len() > 1024 || self.fuel == 0 {
                        self.partial = true;
                        return Values::new();
                    }
                }
            }
        }
        out
    }

    fn project_writes(&mut self, s: &State, base: &str, field: &str, out: &mut Values) {
        for ((address, site, slot, pointer), transfers) in &s.writes {
            if base != address || (field == "*" && !*pointer) {
                continue;
            }
            if s.called.contains(site) && !out.is_empty() {
                let previous = std::mem::take(out);
                for mut v in previous {
                    self.bytes = self.bytes.saturating_sub(160);
                    if self.bytes == 0 {
                        self.partial = true;
                        return;
                    }
                    v.through.push(Frame {
                        site: *site,
                        slot: *slot,
                        port: format!("{slot}.{field}"),
                        preserve: true,
                        ..Frame::default()
                    });
                    out.insert(v);
                }
            }
            for value in transfers {
                self.bytes = self.bytes.saturating_sub(value.cost());
                if self.bytes == 0 {
                    self.partial = true;
                    return;
                }
                let mut value = value.clone();
                if let Some(ret) = value.through.last_mut() {
                    ret.port = format!("{slot}.{field}");
                    out.insert(value);
                }
            }
        }
    }

    pub(super) fn effects(&mut self, n: Node<'_>, s: &mut State) {
        // Passing an object can expose its fields but cannot rebind a scalar
        // local. Without an observed field load there is no demand to enqueue.
        let Some(mut call) = super::super::frontend::call(n, self.source) else {
            return;
        };
        self.observe_address(call.callee, s);
        let site = (super::super::super::call_expressions::site(call.callee).start_byte()
            - self.base) as u32;
        if self.shared_objects {
            if call
                .args
                .iter()
                .any(|arg| s.formal(text(*arg, self.source)).is_some())
            {
                if let Some(env) = self.environment(&mut call.args, s)
                    && env != 0
                {
                    if self.relays.insert((site, env)) {
                        self.bytes = self.bytes.saturating_sub(40);
                    }
                    s.called.insert(site);
                } else {
                    self.partial = true;
                }
            }
            if !self.field_reads {
                return;
            }
        }
        let mut writes = Vec::new();
        for (slot, arg) in call.args.into_iter().enumerate() {
            let Some(name) = self.slot(arg, s) else {
                continue;
            };
            if let Some(points) = s.pointers.get(&name) {
                writes.extend(
                    points
                        .iter()
                        .map(|p| (p.clone(), site, slot as u32, !self.shared_objects)),
                );
            } else if text(arg, self.source).starts_with('&') || self.shared_objects {
                writes.push((
                    name,
                    site,
                    slot as u32,
                    text(arg, self.source).starts_with('&'),
                ));
            }
        }
        if writes.is_empty() {
            return;
        }
        let values = self.read(n, s, 0);
        if values.len().saturating_mul(writes.len()) > 1024 || s.writes.len() > 1024 {
            self.partial = true;
            return;
        }
        let cost = values
            .iter()
            .map(Transfer::cost)
            .sum::<usize>()
            .saturating_mul(writes.len());
        if self.bytes <= cost {
            self.partial = true;
            self.bytes = 0;
            return;
        }
        self.bytes -= cost;
        s.called.insert(site);
        for write in writes {
            s.writes
                .entry(write)
                .or_default()
                .extend(values.iter().cloned());
        }
    }
}
