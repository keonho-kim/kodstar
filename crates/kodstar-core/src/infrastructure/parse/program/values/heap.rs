// Purpose: Track allocation sites, points-to sets and field-sensitive strong and weak updates.
// Pattern: Flow-sensitive abstract heap.
// Usage: Expression transfers and CFG assignments consult the same abstract locations.
// Related: crates/kodstar-core/src/infrastructure/parse/program/values.rs, crates/kodstar-core/src/infrastructure/parse/program/values/transfers.rs.

use super::{BTreeSet, Evaluation, Node, Program, State, Store, Values, parameter, text};
impl Evaluation<'_> {
    pub(super) fn slot(&self, n: Node<'_>, s: &State) -> Option<String> {
        if n.byte_range().len() > 128 {
            return None;
        }
        if matches!(
            n.kind(),
            "subscript" | "subscript_expression" | "index_expression"
        ) {
            let base = n
                .child_by_field_name("value")
                .or_else(|| n.child_by_field_name("argument"))
                .or_else(|| n.named_child(0))?;
            let key = n
                .child_by_field_name("subscript")
                .or_else(|| n.child_by_field_name("index"))
                .or_else(|| n.named_child(1))?;
            let part = if let Some(name) = self.component(key) {
                name
            } else {
                match s.constants.evaluate(key, self.source, 0)? {
                    super::super::constants::Constant::Int(i) => i.to_string(),
                    super::super::constants::Constant::Text(v)
                        if !v.is_empty() && !v.contains('.') =>
                    {
                        v.to_string()
                    }
                    _ => return None,
                }
            };
            return Some(format!("{}.{}", self.slot(base, s)?, part));
        }
        let raw = text(n, self.source);
        let mut path = raw.trim_start_matches(['*', '&']).replace("->", ".");
        if self.language == crate::Language::CommonLisp {
            path = crate::domain::resolve::lisp::key(&path);
        }
        if path.is_empty()
            || !path
                .chars()
                .all(|c| c.is_alphanumeric() || "_.$".contains(c))
        {
            return None;
        }
        Some(path)
    }

    // Resolve every indirection in order. A write through a pointer-to-pointer
    // changes the final storage cell, not the pointer stored one level up.
    pub(super) fn locations(&self, n: Node<'_>, s: &State) -> Vec<String> {
        let Some(path) = self.slot(n, s) else {
            return vec![];
        };
        let raw = text(n, self.source).trim();
        let mut names = vec![String::new()];
        let mut segments = path.split('.').peekable();
        while let Some(segment) = segments.next() {
            for name in &mut names {
                if !name.is_empty() {
                    name.push('.');
                }
                name.push_str(segment);
            }
            let count = if segments.peek().is_some() {
                1
            } else {
                raw.bytes().take_while(|b| *b == b'*').count()
            };
            for _ in 0..count {
                if !names.iter().any(|k| s.pointers.contains_key(k)) {
                    break;
                }
                let mut expanded = BTreeSet::new();
                for name in names {
                    if let Some(points) = s.pointers.get(&name) {
                        expanded.extend(points.iter().cloned());
                    } else {
                        expanded.insert(name);
                    }
                    if expanded.len() > 1024 {
                        return Vec::new();
                    }
                }
                names = expanded.into_iter().collect();
            }
        }
        names
    }

    pub(super) fn roots(&self, n: Node<'_>, state: &State) -> Vec<String> {
        let paths = self.locations(n, state);
        if paths.len() == 1
            && let Some(points) = state.pointers.get(&paths[0])
        {
            return points.iter().cloned().collect();
        }
        paths
    }

    pub(super) fn result(&mut self, n: Node<'_>, s: &mut State, depth: u8) -> Values {
        let literal = matches!(
            n.kind(),
            "object" | "dictionary" | "array" | "list" | "tuple"
        );
        if !literal && !s.fields {
            return self.read(n, s, depth);
        }
        let (mut terms, roots) = if literal {
            let root = format!("@{}", n.start_byte() - self.base);
            self.aggregate(n, s, &root, depth);
            (Values::new(), vec![root])
        } else {
            (self.read(n, s, depth), self.roots(n, s))
        };
        for root in roots {
            let prefix = format!("{root}.");
            for (name, values) in s.values.range(prefix.clone()..) {
                let Some(field) = name.strip_prefix(&prefix) else {
                    break;
                };
                for v in values {
                    self.bytes = self.bytes.saturating_sub(v.cost() + field.len());
                    if self.bytes == 0 {
                        self.partial = true;
                        return terms;
                    }
                    let mut v = v.clone();
                    v.output = field.to_owned();
                    terms.insert(v);
                }
            }
        }
        terms
    }

    fn aggregate(&mut self, right: Node<'_>, s: &mut State, root: &str, depth: u8) {
        if depth > 20 || self.fuel == 0 {
            self.partial = true;
            return;
        }
        let keyed = matches!(right.kind(), "dictionary" | "object");
        for (i, entry) in right
            .named_children(&mut right.walk())
            .filter(|e| !e.is_extra())
            .enumerate()
        {
            self.fuel = self.fuel.saturating_sub(1);
            if self.fuel == 0 || self.bytes < 128 {
                self.partial = true;
                return;
            }
            let (key, val) = if keyed {
                if let Some((key, val)) = entry
                    .child_by_field_name("key")
                    .zip(entry.child_by_field_name("value"))
                {
                    let Some(name) = self.component(key) else {
                        self.partial = true;
                        continue;
                    };
                    (name, val)
                } else if entry.kind() == "shorthand_property_identifier" {
                    (text(entry, self.source).to_owned(), entry)
                } else {
                    self.partial = true;
                    continue;
                }
            } else {
                (i.to_string(), entry)
            };
            let path = format!("{root}.{key}");
            if matches!(
                val.kind(),
                "object" | "dictionary" | "array" | "list" | "tuple"
            ) {
                self.aggregate(val, s, &path, depth + 1);
                continue;
            }
            let values = self.read(val, s, depth + 1);
            self.bytes = self.bytes.saturating_sub(
                128 + path.len() + values.iter().map(super::Transfer::cost).sum::<usize>(),
            );
            if self.bytes == 0 {
                self.partial = true;
                return;
            }
            if let Some(slot) = self.slot(val, s)
                && let Some(points) = s.pointers.get(&slot).cloned()
            {
                s.pointers.insert(path.clone(), points);
            }
            s.fields = true;
            s.values.insert(path, values);
        }
    }

    fn component(&self, key: Node<'_>) -> Option<String> {
        let name = match key.kind() {
            "property_identifier" | "integer" | "number" | "number_literal" | "integer_literal" => {
                text(key, self.source)
            }
            _ => super::super::super::literals::string(key, self.source)?,
        };
        (!name.is_empty()
            && name
                .chars()
                .all(|v| v.is_alphanumeric() || matches!(v, '_' | '$')))
        .then(|| name.to_owned())
    }
    pub(super) fn assign(
        &mut self,
        left: Node<'_>,
        right: Node<'_>,
        s: &mut State,
        ir: &mut Program,
        line: u32,
    ) {
        let native = matches!(self.language, crate::Language::C | crate::Language::Cpp);
        let pointer_declaration = native
            && left.kind() == "function_declarator"
            && left
                .child_by_field_name("declarator")
                .is_some_and(|d| d.kind() == "parenthesized_declarator");
        let left = if matches!(
            left.kind(),
            "pointer_declarator" | "function_declarator" | "expression_list"
        ) {
            parameter(left).unwrap_or(left)
        } else {
            left
        };
        let right = if right.kind() == "expression_list" && right.named_child_count() == 1 {
            right.named_child(0).unwrap_or(right)
        } else {
            right
        };
        let names = self.locations(left, s);
        if names.is_empty() {
            self.partial = true;
            return;
        }
        let aggregate = matches!(
            right.kind(),
            "object" | "dictionary" | "array" | "list" | "tuple"
        );
        let closure = s.closure(right, self.source).map(|v| v.byte_range());
        let mut value = if aggregate || closure.is_some() {
            Values::new()
        } else {
            self.read(right, s, 0)
        };
        if !s.guards.is_empty() {
            value = value
                .into_iter()
                .map(|mut term| {
                    term.guards.extend(s.guards.iter().cloned());
                    term.guards.sort_unstable();
                    term.guards.dedup();
                    term
                })
                .collect();
        }
        let allocate = aggregate
            || self.shared_objects
                && matches!(
                    right.kind(),
                    "new_expression" | "object_creation_expression" | "call" | "call_expression"
                );
        let points = if allocate {
            let root = format!("@{}", right.start_byte() - self.base);
            if aggregate {
                self.aggregate(right, s, &root, 0);
            }
            Some(BTreeSet::from([root]))
        } else if text(right, self.source).starts_with('&') {
            Some(self.locations(right, s).into_iter().collect())
        } else {
            let mut result = BTreeSet::new();
            for path in self.locations(right, s) {
                if let Some(targets) = s.pointers.get(&path) {
                    result.extend(targets.iter().cloned());
                } else if self.shared_objects
                    && right.kind() == "identifier"
                    && !names.contains(&path)
                {
                    result.insert(path);
                }
            }
            (!result.is_empty()).then_some(result)
        };
        let strong = names.len() == 1;
        let producer = strong
            .then(|| s.producer(right, self.source, self.base))
            .flatten();
        let constant = if strong {
            s.constants.evaluate(right, self.source, 0)
        } else {
            None
        };
        for name in names {
            if native && (pointer_declaration || !s.functions.is_empty()) {
                let rhs = text(right, self.source).trim_start_matches('&');
                let address = s.functions.get(rhs).cloned().or_else(|| {
                    (pointer_declaration
                        && rhs.len() <= 256
                        && !rhs.is_empty()
                        && rhs.chars().all(|c| c == '_' || c.is_alphanumeric()))
                    .then(|| smol_str::SmolStr::new(rhs))
                });
                if strong && let Some(value) = address {
                    s.functions.insert(name.clone(), value);
                } else {
                    s.functions.remove(&name);
                }
            }
            if strong && let Some(range) = &closure {
                s.closures.insert(name.clone(), range.clone());
            } else {
                s.closures.remove(&name);
            }
            if strong && s.formal(text(right, self.source)).is_some() {
                s.transformed.remove(&name);
            } else {
                s.transformed.insert(name.clone());
            }
            if let Some(site) = producer {
                s.producers.insert(name.clone(), site);
            } else {
                s.producers.remove(&name);
            }
            s.constants.assign(&name, constant.clone());
            s.fields |= name.contains('.');
            if name.contains('.') || text(left, self.source).starts_with('*') {
                let address =
                    if let Some(number) = name.strip_prefix('@').and_then(|s| s.split_once('.')) {
                        let raw = text(left, self.source);
                        format!(
                            "{}.{}",
                            raw.split(['.', '[']).next().unwrap_or(raw),
                            number.1
                        )
                    } else {
                        name.clone()
                    };
                if strong && let Some(port) = ir.port(&address) {
                    s.definite.insert(port);
                }
                ir.stores
                    .push(Store(line, address, value.iter().cloned().collect()));
            }
            if strong {
                s.writes.retain(|(root, _, _, _), _| root != &name);
                if let Some(ref targets) = points {
                    s.pointers.insert(name.clone(), targets.clone());
                } else {
                    s.pointers.remove(&name);
                }
                let prefix = format!("{name}.");
                while let Some((key, _)) = s
                    .values
                    .range(prefix.clone()..)
                    .next()
                    .filter(|(key, _)| key.starts_with(&prefix))
                {
                    s.values.remove(&key.clone());
                }
                s.values.insert(name, value.clone());
            } else {
                if let Some(ref targets) = points {
                    s.pointers
                        .entry(name.clone())
                        .or_default()
                        .extend(targets.iter().cloned());
                }
                s.values
                    .entry(name)
                    .or_default()
                    .extend(value.iter().cloned());
            }
        }
    }
}

impl State {
    pub(super) fn forward_pointees(
        &self,
        ir: &Program,
        outputs: &mut std::collections::BTreeMap<String, Vec<super::Transfer>>,
        guaranteed: &mut BTreeSet<String>,
        eval: &mut Evaluation<'_>,
    ) {
        use crate::domain::program::{Frame, Transfer};
        for ((address, site, slot, pointer), values) in &self.writes {
            if !pointer || !address.starts_with('*') {
                continue;
            }
            let Some(port) = ir.port(address) else {
                continue;
            };
            let terms = outputs.entry(port.clone()).or_insert_with(|| {
                self.values
                    .get(&address[1..])
                    .map(|s| s.iter().cloned().collect())
                    .unwrap_or_default()
            });
            let dest = format!("{slot}.*");
            if self.called.contains(site) {
                guaranteed.insert(port);
                for t in &mut *terms {
                    eval.bytes = eval.bytes.saturating_sub(144);
                    if eval.bytes == 0 {
                        eval.partial = true;
                        return;
                    }
                    t.through.push(Frame {
                        site: *site,
                        slot: *slot,
                        port: dest.clone(),
                        preserve: true,
                        ..Default::default()
                    });
                }
            }
            for value in values {
                eval.bytes = eval.bytes.saturating_sub(Transfer::cost(value));
                if eval.bytes == 0 {
                    eval.partial = true;
                    return;
                }
                let mut t = value.clone();
                if let Some(f) = t.through.last_mut() {
                    f.port.clone_from(&dest);
                    terms.push(t);
                }
            }
        }
    }
}
