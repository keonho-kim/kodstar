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
    // An opaque body can still have an unconditional, known structural role.
    pub(super) conditional: bool,
    pub(super) may_be_undefined: bool,
    pub(super) replacement_after_reset: Option<Target>,
    pub(super) shadows_includer: bool,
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
        conditional: bool,
        opaque: bool,
    },
    Undef {
        key: i64,
        paired: bool,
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
            Event::Define {
                target,
                conditional,
                opaque,
            } => {
                let uncertain = conditional || opaque;
                // A conditional #undef before this definition was harmless,
                // but a second visit after it can invalidate the new target.
                if !uncertain && result.targets.is_empty() {
                    conditional_files.clear();
                }
                // After an optional header defines and undefines a callback,
                // a new unconditional definition controls the token stream.
                // Keep every provider for reference and dependency lookup.
                result.replacement_after_reset =
                    (!conditional && result.may_be_undefined).then_some(target);
                // A default guarded solely by the absence of its own name
                // fills the undefined branch without displacing other variants.
                if !conditional || result.may_be_undefined && c.cached_row(
                    "SELECT EXISTS(SELECT 1 FROM symbols s LEFT JOIN cxx_guards g ON g.file=s.file_id
                     WHERE s.id=?1 AND s.condition IN ('(!defined('||s.name||'))',
                         '(!defined('||s.name||')) && '||g.type_name)
                     AND EXISTS(SELECT 1 FROM bindings_rows b WHERE b.file_id=s.file_id
                         AND b.kind=(SELECT id FROM atoms WHERE value='native_macro_undef')
                         AND b.name_key=?2 AND b.start_byte<s.start_byte))",
                    [target.id,key],|r|r.get::<_,bool>(0))? {
                    result.may_be_undefined = false;
                }
                result.targets.push(target);
                result.uncertain |= uncertain;
                result.conditional |= conditional;
            }
            Event::Undef {
                key: removed,
                paired,
                conditional,
            } => {
                if removed == key {
                    result.shadows_includer = true;
                    result.replacement_after_reset = None;
                }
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
                        result.conditional = true;
                        result.may_be_undefined |= !paired;
                    }
                } else {
                    guards.remove(&removed);
                    if removed == key {
                        result.targets.clear();
                        result.uncertain = false;
                        result.conditional = false;
                        result.may_be_undefined = false;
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

// A header may consume macros supplied by its includer. Replay only the
// prefix before the include, never a caller's later definitions. Different
// providers, a missing branch, cycles and exhausted work cannot certify a
// common replacement. Even a unique inherited result remains a candidate.
pub(super) fn inherited(
    c: &Sql<'_>,
    index: Option<&Index>,
    origin: i64,
    key: i64,
    cancel: &Cancellation,
    require_same_targets: bool,
) -> Result<Option<Visible>> {
    let Some(stream) = Stream::new(c, index, key)? else {
        return Ok(None);
    };
    let mut pending = vec![(origin, 0usize)];
    let mut visited = BTreeSet::new();
    let mut common = None::<Visible>;
    let guarded = stream.guard(origin)?.is_some();
    let mut remaining = 512;
    let mut q = c.cached_prepare(
        "SELECT file,site FROM cxx_include_conditions
        WHERE target=?1 AND scope=0 ORDER BY file,site LIMIT 513",
    )?;
    while let Some((current, depth)) = pending.pop() {
        if depth >= 8 {
            return Ok(None);
        }
        if !visited.insert(current) {
            continue;
        }
        let mut parents = q.query([current])?;
        let mut seen = false;
        while let Some(parent) = parents.next()? {
            cancel.check()?;
            if remaining == 0 {
                return Ok(None);
            }
            remaining -= 1;
            seen = true;
            let file = parent.get(0)?;
            if file == origin {
                if guarded {
                    continue;
                }
                return Ok(None);
            }
            let mut active = visible(c, index, file, key, parent.get(1)?, Some(cancel))?;
            if active.incomplete || active.may_be_undefined {
                return Ok(None);
            }
            if active.targets.is_empty() {
                if active.shadows_includer {
                    return Ok(None);
                }
                pending.push((file, depth + 1));
            } else {
                if let Some(previous) = common.as_mut()
                    && previous.targets != active.targets
                {
                    if require_same_targets {
                        return Ok(None);
                    }
                    previous.targets.extend(active.targets);
                    previous.targets.sort_unstable();
                    previous.targets.dedup();
                    if previous.targets.len() > 16 {
                        return Ok(None);
                    }
                    continue;
                }
                active.conditional = true;
                active.uncertain = true;
                common = Some(active);
            }
        }
        if !seen {
            return Ok(None);
        }
    }
    Ok(common)
}
