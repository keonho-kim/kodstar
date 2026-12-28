// Purpose: 필요한 코드 coverage의 투영만 제한된 횟수·메모리에서 지연 생성.
// Pattern: Bounded Candidate Stream.
// Usage: parser가 성공한 coverage를 갱신하며 다음 입력을 요청.
// Related: crates/kodstar-core/src/infrastructure/parse/conditional/mod.rs, crates/kodstar-core/src/infrastructure/parse/conditional/coverage.rs.

use super::{Plan, Values, coverage::Coverage, limit, projection::Active};
use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::Result;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

pub(in crate::infrastructure::parse) struct Choices<'a> {
    plan: &'a Plan,
    cancel: &'a Cancellation,
    position: usize,
    seen: HashSet<Active>,
    witness: Option<Values<'a>>,
    bytes: usize,
}

impl<'a> Choices<'a> {
    pub(super) fn new(plan: &'a Plan, cancel: &'a Cancellation) -> Self {
        Self {
            plan,
            cancel,
            position: 0,
            seen: HashSet::new(),
            witness: None,
            bytes: 0,
        }
    }

    // Each guard supplies two views, differing only in the default for
    // unconstrained variables. Solve the guard once, in source order.
    fn activation(&mut self, position: usize) -> Result<Option<Active>> {
        let position = if let Some(groups) = &self.plan.bundles {
            if let Some(group) = groups.get(position) {
                return Ok(Some(group.clone()));
            }
            position - groups.len() + 2
        } else {
            position
        };
        let default = position % 2 == 1;
        if position < 2 {
            return self
                .plan
                .active(&Values::new(), default, self.cancel)
                .map(Some);
        }
        if !default {
            let region = &self.plan.regions[(position - 2) / 2];
            self.witness = if region.independent_constant {
                None
            } else {
                region.guard.witness(self.cancel)?
            };
        }
        let Some(values) = self.witness.as_ref() else {
            return Ok(None);
        };
        if values.values().all(|v| *v == default) {
            return Ok(None);
        }
        self.plan.active(values, default, self.cancel).map(Some)
    }

    pub(in crate::infrastructure::parse) fn next_active(
        &mut self,
        coverage: &Coverage,
        parsed: bool,
    ) -> Result<Option<Active>> {
        if parsed && coverage.complete() {
            return Ok(None);
        }
        let count = match &self.plan.bundles {
            Some(groups) if self.plan.regions.len() > super::INDIVIDUAL_LIMIT => groups.len(),
            Some(groups) => groups.len() + 2 * self.plan.regions.len(),
            None => 2 + 2 * self.plan.regions.len(),
        };
        while self.position < count {
            self.cancel.check()?;
            let position = self.position;
            self.position += 1;
            let Some(active) = self.activation(position)? else {
                continue;
            };
            if parsed && !coverage.needs(&active) {
                continue;
            }
            if !self.seen.insert(Arc::clone(&active)) {
                continue;
            }
            self.bytes = self
                .bytes
                .saturating_add(std::mem::size_of_val(&*active).saturating_add(128));
            if self.seen.len() > 256 || self.bytes > self.plan.budget {
                return Err(limit("projection count or bytes"));
            }
            return Ok(Some(active));
        }
        Ok(None)
    }
}

impl Plan {
    // Keep the original guard, activation bit and coverage requirement.
    // Only omit the extra witness when the default already exposes the
    // definition and varying its name cannot affect any other region.
    pub(super) fn mark_independent_constants(
        &mut self,
        source: &[u8],
        cancel: &Cancellation,
    ) -> Result<()> {
        // At most one borrowed name per directive pair. The scanner charges
        // 256 bytes per directive against the conditional workspace.
        let mut names = HashMap::new();
        let empty = Values::new();
        for (i, pair) in self.directives.windows(2).enumerate() {
            cancel.check()?;
            let region = &self.regions[i + 1];
            if let Some(name) = constant_guard(
                &source[pair[0].clone()],
                &source[region.range.clone()],
                &source[pair[1].clone()],
            ) && region.guard.evaluate(&empty, Some(false)) == Some(true)
            {
                names.insert(name.as_bytes(), (i + 1, 0u8));
            }
        }
        if names.is_empty() {
            return Ok(());
        }
        // Counting comments and literals too is conservative. A repeated
        // guard, #undef, or use elsewhere always retains normal enumeration.
        for (i, word) in source
            .split(|b| !b.is_ascii_alphanumeric() && *b != b'_')
            .enumerate()
        {
            if i.is_multiple_of(128) {
                cancel.check()?;
            }
            if (1..=512).contains(&word.len())
                && let Some((_, count)) = names.get_mut(word)
            {
                *count = count.saturating_add(1);
            }
        }
        for (index, count) in names.into_values() {
            self.regions[index].independent_constant = count == 2;
        }
        Ok(())
    }

    pub(super) fn active(
        &self,
        values: &Values<'_>,
        default: bool,
        cancel: &Cancellation,
    ) -> Result<Arc<[u64]>> {
        let mut active = vec![0u64; self.regions.len().div_ceil(64)];
        for (index, region) in self.regions.iter().enumerate() {
            if index.is_multiple_of(128) {
                cancel.check()?;
            }
            if !region.range.is_empty()
                && region.guard.evaluate(values, Some(default)) == Some(true)
            {
                active[index / 64] |= 1 << (index % 64);
            }
        }
        Ok(active.into())
    }
}

fn constant_guard<'a>(open: &'a [u8], body: &[u8], close: &[u8]) -> Option<&'a str> {
    if open.len() > 512 || body.len() > 512 || close.len() > 512 {
        return None;
    }
    fn directive(bytes: &[u8]) -> Option<&str> {
        let line = std::str::from_utf8(bytes)
            .ok()?
            .trim_ascii()
            .strip_prefix('#')?
            .trim_ascii_start();
        (!line.contains(['\n', '\r'])).then_some(line)
    }
    fn identifier(name: &str) -> bool {
        name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    }
    let (kind, name) = directive(open)?.split_once([' ', '\t'])?;
    let name = name.trim_ascii();
    if kind != "ifndef" || !identifier(name) || directive(close)? != "endif" {
        return None;
    }
    let (kind, definition) = directive(body)?.split_once([' ', '\t'])?;
    let (key, value) = definition.trim_ascii_start().split_once([' ', '\t'])?;
    if kind != "define" || key != name {
        return None;
    }
    // A bare integer or a single cast of one integer. No expressions,
    // continuations, additional directives or function-like definitions.
    let value = value.trim_ascii();
    let number = if let Some(cast) = value.strip_prefix("((") {
        let (ty, rest) = cast.split_once(')')?;
        if !identifier(ty.trim_ascii()) {
            return None;
        }
        rest.strip_suffix(')')?.trim_ascii()
    } else {
        value
    };
    let number = number.strip_suffix(['L', 'l', 'U', 'u']).unwrap_or(number);
    let valid = if let Some(hex) = number
        .strip_prefix("0x")
        .or_else(|| number.strip_prefix("0X"))
    {
        !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())
    } else if number.starts_with('0') {
        number.bytes().all(|b| matches!(b, b'0'..=b'7'))
    } else {
        !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
    };
    valid.then_some(name)
}
