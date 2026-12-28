// Purpose: 서로 충돌하지 않는 전처리 분기를 묶어 큰 헤더의 반복 파싱을 줄인다.
// Pattern: Bounded Greedy Cover.
// Usage: 조건부 계획이 활성 구간 비트맵을 한 번 계산하고 구문 분석과 재생이 공유한다.
// Related: crates/kodstar-core/src/infrastructure/parse/conditional/choices.rs, crates/kodstar-core/src/infrastructure/parse/conditional/coverage.rs.

use super::{Plan, Values};
use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use std::sync::Arc;

impl Plan {
    pub(super) fn bundle(&self, cancel: &Cancellation) -> Result<Vec<Arc<[u64]>>> {
        let empty = Values::new();
        let mut covered = self.active(&empty, false, cancel)?.to_vec();
        let all = self.active(&empty, true, cancel)?;
        let mut views = vec![Arc::from(covered.clone()), Arc::clone(&all)];
        for (dst, word) in covered.iter_mut().zip(all.iter()) {
            *dst |= word;
        }
        let bytes_per_view = covered.len() * 8 + 128;
        let limit = (self.budget / 2 / bytes_per_view).min(256);
        // Work in source order. A satisfying partial assignment remains true
        // after additional compatible keys are fixed. Re-evaluate the whole
        // guard to retain enclosing #if and mutually exclusive #elif arms.
        for (i, region) in self.regions.iter().enumerate() {
            cancel.check()?;
            if covered[i / 64] & (1 << (i % 64)) != 0 || !region.has_code {
                continue;
            }
            if views.len() >= limit {
                break;
            }
            let Some(mut group) = region.guard.witness(cancel)? else {
                continue;
            };
            let max_keys = self.budget / 2 / 128;
            for (j, other) in self.regions.iter().enumerate().skip(i + 1) {
                if covered[j / 64] & (1 << (j % 64)) != 0 || !other.has_code {
                    continue;
                }
                cancel.check()?;
                if group.len() >= max_keys {
                    break;
                }
                if other.guard.evaluate(&group, None).is_some() {
                    continue;
                }
                let Some(values) = other.guard.witness(cancel)? else {
                    continue;
                };
                if values.len() + group.len() <= max_keys
                    && values
                        .iter()
                        .all(|(key, value)| group.get(key).is_none_or(|prior| prior == value))
                {
                    group.extend(values);
                }
            }
            let view = self.active(&group, false, cancel)?;
            for (dst, word) in covered.iter_mut().zip(view.iter()) {
                *dst |= word;
            }
            views.push(view);
        }
        // Coverage is checked again after parsing. A budget-exhausted plan
        // reports the first missing region instead of erasing the whole file.
        Ok(views)
    }
}
