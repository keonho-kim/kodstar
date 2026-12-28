// Purpose: 포함 순서와 가드, 선언·해제를 적용해 사용 지점의 매크로 집합을 계산한다.
// Pattern: Ordered Lookup.
// Usage: 호출 해석과 매크로 요구 검증이 같은 지시문 스트림을 읽는다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/macros/directives.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/macros/memo.rs.

use super::directives::{Index, Stream};
use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use crate::infrastructure::index::cached::Sql;
use std::collections::{BTreeMap, BTreeSet};

// Preserve the directive kind in both the snapshot and SQL fallback.
// Bare names and macro-only argument syntax require opposite kinds.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Target {
    pub id: i64,
    pub object_like: bool,
}

#[derive(Clone, Default)]
pub(super) struct Visible {
    pub targets: Vec<Target>,
    pub incomplete: bool,
    pub(super) uncertain: bool,
}

pub(super) enum Event {
    Include {
        file: i64,
        guard: Option<i64>,
        conditional: bool,
        depth: u8,
    },
    Define {
        target: Target,
        uncertain: bool,
    },
    Undef {
        key: i64,
        conditional: bool,
    },
}

// Replay directives in textual order. Only the outer file has a use-site
// cutoff. Push child events backwards to expand an include at its exact site.
// The step bound covers active headers, guards, definitions and pending events.
pub(super) fn visible(
    c: &Sql<'_>,
    index: Option<&Index>,
    origin: i64,
    key: i64,
    position: usize,
    cancel: Option<&Cancellation>,
) -> Result<Visible> {
    let mut result = Visible::default();
    let Some(stream) = Stream::new(c, index, key)? else {
        return Ok(result);
    };
    let mut pending = vec![Event::Include {
        file: origin,
        guard: stream.guard(origin)?,
        conditional: false,
        depth: 0,
    }];
    let mut guards = BTreeMap::new();
    let mut conditional_files = BTreeSet::new();
    let mut path = [0i64; 64];
    let mut remaining = 2048usize;
    while let Some(event) = pending.pop() {
        if let Some(token) = cancel {
            token.check()?;
        }
        match event {
            Event::Define { target, uncertain } => {
                // A conditional #undef before this definition was harmless,
                // but a second visit after it can invalidate the new target.
                if !uncertain && result.targets.is_empty() {
                    conditional_files.clear();
                }
                result.targets.push(target);
                result.uncertain |= uncertain;
            }
            Event::Undef {
                key: removed,
                conditional,
            } => {
                // A definite removal can make a later conditional definition
                // relevant again. A guard reset can reopen an entire subtree.
                if !conditional || guards.get(&removed) == Some(&true) {
                    conditional_files.clear();
                }
                if conditional {
                    if let Some(active) = guards.get_mut(&removed) {
                        *active = false;
                    }
                    if removed == key && !result.targets.is_empty() {
                        result.uncertain = true;
                    }
                } else {
                    guards.remove(&removed);
                    if removed == key {
                        result.targets.clear();
                        result.uncertain = false;
                    }
                }
            }
            Event::Include {
                file,
                guard,
                mut conditional,
                depth,
            } => {
                // Depth-first order keeps exactly the current ancestors in
                // this prefix. A back edge does not hide later siblings.
                let level = usize::from(depth);
                if path[..level].contains(&file) {
                    continue;
                }
                if let Some(guard) = guard {
                    // An earlier conditional inclusion may or may not have set
                    // the guard. A definite occurrence prevents later re-entry.
                    if guards.get(&guard) == Some(&true) {
                        continue;
                    }
                    if guard > 0 && !conditional {
                        // A named guard can itself be reset by a previously
                        // visited conditional header. #pragma once cannot.
                        conditional_files.clear();
                    }
                    let seen = guards.insert(guard, !conditional);
                    conditional |= seen.is_some();
                }
                // Possible branches only add alternatives. Replay them only
                // when a definition or guard transition changes visibility.
                if conditional && !conditional_files.insert(file) {
                    continue;
                }
                if level == path.len() {
                    result.incomplete = true;
                    continue;
                }
                path[level] = file;
                let before = if depth == 0 {
                    position as i64
                } else {
                    i64::MAX
                };
                let mut push = |event| {
                    if remaining == 0 {
                        return false;
                    }
                    remaining -= 1;
                    pending.push(event);
                    true
                };
                if !stream.visit(file, before, depth, conditional, &mut push, cancel)? {
                    result.incomplete = true;
                    return Ok(result);
                }
            }
        }
    }
    result.targets.sort_unstable();
    result.targets.dedup();
    Ok(result)
}
