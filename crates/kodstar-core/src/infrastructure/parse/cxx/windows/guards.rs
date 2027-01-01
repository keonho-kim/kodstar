// Purpose: C 번역 단위에서 지시문이 뒤의 사용을 지배하는 어휘 구간을 증명한다.
// Pattern: Interval Index.
// Usage: 분할 추출기가 직접 전달하는 별칭의 적용 범위를 확인한다.
// Related: crates/kodstar-core/src/infrastructure/parse/conditional/directives.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/macros/lookup.rs.

use crate::domain::{cancellation::Cancellation, diagnostics::Result, facts::Binding};
use crate::infrastructure::parse::conditional::directives;
use std::ops::Range;

#[derive(Default)]
pub(super) struct Ranges {
    definitions: Vec<(usize, usize)>,
    arms: Vec<Arm>,
}

struct Arm {
    end: usize,
    parent: Option<usize>,
    defined: Option<usize>,
}
struct Frame {
    arm: usize,
    guard: Option<Range<usize>>,
}

impl Ranges {
    pub(super) fn read(source: &[u8], limit: usize, cancel: &Cancellation) -> Result<Self> {
        let mut table = Self::default();
        let mut stack = Vec::<Frame>::new();
        let mut valid = true;
        directives::visit(source, cancel, |range, raw| {
            if !valid {
                return Ok(());
            }
            if 64 * (table.definitions.len() + table.arms.len() + 1) > limit || stack.len() > 128 {
                valid = false;
                return Ok(());
            }
            let raw = raw.trim_ascii_start();
            let (kind, rest) = raw.split_at(
                raw.find(|c: char| !c.is_ascii_alphabetic())
                    .unwrap_or(raw.len()),
            );
            let rest = rest.trim_ascii_start();
            let key = rest
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .next()
                .unwrap_or("");
            match kind {
                "if" | "ifdef" | "ifndef" => {
                    let start = range.end - rest.len();
                    let guard =
                        (kind == "ifndef" && !key.is_empty() && rest.trim_ascii_end() == key)
                            .then_some(start..start + key.len());
                    let arm = table.arms.len();
                    table.arms.push(Arm {
                        end: source.len(),
                        parent: stack.last().map(|f| f.arm),
                        defined: None,
                    });
                    stack.push(Frame { arm, guard });
                }
                "else" | "elif" => {
                    let Some(frame) = stack.last_mut() else {
                        valid = false;
                        return Ok(());
                    };
                    let prior = &mut table.arms[frame.arm];
                    prior.end = range.start;
                    // An alternative branch means this is not a single-use
                    // include guard. Do not infer visibility beyond it.
                    prior.defined = None;
                    let parent = prior.parent;
                    frame.guard = None;
                    frame.arm = table.arms.len();
                    table.arms.push(Arm {
                        end: source.len(),
                        parent,
                        defined: None,
                    });
                }
                "endif" => {
                    let Some(frame) = stack.pop() else {
                        valid = false;
                        return Ok(());
                    };
                    table.arms[frame.arm].end = range.start;
                }
                "undef" => {
                    for frame in &mut stack {
                        if frame
                            .guard
                            .as_ref()
                            .is_some_and(|g| &source[g.clone()] == key.as_bytes())
                        {
                            table.arms[frame.arm].defined = None;
                            frame.guard = None;
                        }
                    }
                }
                "define" => {
                    if let Some(frame) = stack.last() {
                        if frame
                            .guard
                            .as_ref()
                            .is_some_and(|g| &source[g.clone()] == key.as_bytes())
                        {
                            table.arms[frame.arm].defined = Some(range.start);
                        }
                        table.definitions.push((range.start, frame.arm));
                    }
                }
                _ => {}
            }
            Ok(())
        })?;
        Ok(if valid && stack.is_empty() {
            table
        } else {
            Self::default()
        })
    }

    pub(super) fn binding(&self, b: &Binding, bytes: usize) -> Option<Binding> {
        if !matches!(b.kind, "native_macro_object" | "native_macro_definition")
            || b.module.is_none()
            || b.target.is_none()
        {
            return None;
        }
        let i = self
            .definitions
            .binary_search_by_key(&b.span.start_byte, |d| d.0)
            .ok()?;
        let (start, arm) = self.definitions[i];
        let direct = self.arms[arm].end;
        let mut cursor = Some(arm);
        let mut bound = bytes;
        while let Some(index) = cursor {
            let branch = &self.arms[index];
            if branch.defined.is_none_or(|at| at >= start) {
                bound = branch.end;
                break;
            }
            cursor = branch.parent;
        }
        Some(Binding {
            scope: 0,
            name: "<native-alias-region>".to_owned(),
            kind: "native_alias_region",
            target: b.target,
            module: Some(direct.to_string()),
            type_name: None,
            imported_name: Some(bound.to_string()),
            span: b.span,
        })
    }
}
