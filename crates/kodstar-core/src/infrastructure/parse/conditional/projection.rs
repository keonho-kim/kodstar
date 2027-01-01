// Purpose: 조건부 입력 한 벌을 보유하고 바뀐 분기와 보정 바이트만 다시 쓴다.
// Pattern: Delta Update.
// Usage: conditional extraction이 원문 위치를 보존하면서 구문 검사와 선택된 결과 추출에 사용한다.
// Related: crates/kodstar-core/src/infrastructure/parse/conditional/choices.rs, crates/kodstar-core/src/infrastructure/parse/conditional/extraction.rs.

use super::{Plan, Projection, mask};
use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use std::sync::Arc;

pub(super) type Active = Arc<[u64]>;

pub(super) struct Buffer<'a> {
    plan: &'a Plan,
    source: &'a [u8],
    bytes: Vec<u8>,
    previous: Option<Active>,
}

impl<'a> Buffer<'a> {
    pub(super) fn new(plan: &'a Plan, source: &'a [u8]) -> Self {
        let mut bytes = source.to_vec();
        for range in &plan.directives {
            mask(&mut bytes[range.clone()]);
        }
        Self {
            plan,
            source,
            bytes,
            previous: None,
        }
    }

    pub(super) fn select(&mut self, active: &Active, cancel: &Cancellation) -> Result<()> {
        cancel.check()?;
        for (i, &bits) in active.iter().enumerate() {
            let old = self.previous.as_ref().map_or(u64::MAX, |words| words[i]);
            let mut changed = old ^ bits;
            while changed != 0 {
                let index = i * 64 + changed.trailing_zeros() as usize;
                let Some(region) = self.plan.regions.get(index) else {
                    break;
                };
                cancel.check()?;
                let range = region.range.clone();
                if bits & (1 << (index % 64)) != 0 {
                    self.bytes[range.clone()].copy_from_slice(&self.source[range]);
                } else {
                    mask(&mut self.bytes[range]);
                }
                changed &= changed - 1;
            }
        }
        self.previous = Some(active.clone());
        Ok(())
    }
    pub(super) fn view(&self) -> Projection<'_> {
        Projection {
            source: &self.bytes,
            plan: self.plan,
            last_guard: Default::default(),
        }
    }
    // Only replay a witnessed spelling for the exact same source and mask.
    // Always restore the unmodified spelling before extracting any facts.
    pub(super) fn patched<T>(
        &mut self,
        edits: &[Edit],
        parse: impl FnOnce(&[u8]) -> Result<T>,
    ) -> Result<T> {
        for edit in edits {
            self.bytes[edit.at] = edit.after;
        }
        let result = parse(&self.bytes);
        for edit in edits {
            self.bytes[edit.at] = edit.before;
        }
        result
    }
}

pub(super) struct Edit {
    at: usize,
    before: u8,
    after: u8,
}

pub(super) struct Witness {
    pub active: Active,
    pub edits: Option<Box<[Edit]>>,
}
impl Witness {
    pub(super) fn capture(
        active: Active,
        raw: &[u8],
        patched: &[u8],
        remaining: &mut usize,
        cancel: &Cancellation,
    ) -> Result<Self> {
        let edits = if std::ptr::eq(raw, patched) {
            Some(Box::default())
        } else {
            let mut changes = Vec::new();
            for (i, (&before, &after)) in raw.iter().zip(patched).enumerate() {
                if i.is_multiple_of(16384) {
                    cancel.check()?
                }
                if before != after {
                    if (changes.len() + 1) * size_of::<Edit>() > *remaining / 2 {
                        return Ok(Self {
                            active,
                            edits: None,
                        });
                    }
                    changes.push(Edit {
                        at: i,
                        before,
                        after,
                    });
                }
            }
            *remaining -= changes.len() * size_of::<Edit>();
            Some(changes.into_boxed_slice())
        };
        Ok(Self { active, edits })
    }
}

impl Plan {
    // Keep actual branch predicates and offsets for each standalone
    // definition. No token may disappear between the two selections.
    pub(super) fn isolate_definitions(
        &self,
        source: &[u8],
        active: &Active,
    ) -> Option<(Active, Active)> {
        let mut defs = vec![0; active.len()];
        for (i, r) in self.regions.iter().enumerate() {
            let bit = 1u64 << (i % 64);
            if active[i / 64] & bit == 0 {
                continue;
            }
            let text = source[r.range.clone()].trim_ascii();
            if let Some(rest) = text.strip_prefix(b"#").map(<[u8]>::trim_ascii_start)
                && rest.starts_with(b"define")
                && super::super::cxx::tokens::directive_end(text, 0) == Some(text.len())
            {
                defs[i / 64] |= bit;
            }
        }
        if defs.iter().all(|n| *n == 0) {
            return None;
        }
        let body = active
            .iter()
            .zip(&defs)
            .map(|(all, d)| all & !d)
            .collect::<Vec<_>>();
        Some((defs.into(), body.into()))
    }
}
