// Purpose: 조건부 소스의 모든 도달 가능한 분기를 위치 보존 투영으로 준비.
// Pattern: Conditional Parse Plan.
// Usage: 정상 tree를 얻지 못한 native 입력을 parser가 분기별로 추출.
// Related: crates/kodstar-core/src/infrastructure/parse/mod.rs, crates/kodstar-core/src/infrastructure/parse/conditional/facts.rs.

mod bundles;
mod choices;
mod coverage;
pub(super) mod directives;
mod expressions;
mod extraction;
pub(super) mod guards;
mod projection;
pub(super) use extraction::Selection;
pub(super) mod facts;
mod spill;
mod syntax;
#[cfg(test)]
mod tests;

use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, ErrorKind, Result};
use crate::domain::languages::Language;
use directives::Kind;
use expressions::{Expr, Guard, Values, and, not};
use std::ops::Range;
use std::sync::Arc;
use syntax::parse;
use tree_sitter::Node;

const INDIVIDUAL_LIMIT: usize = 128;

struct Region {
    range: Range<usize>,
    guard: Guard,
    independent_constant: bool,
    has_code: bool,
}
struct Frame {
    parent: Guard,
    previous: Guard,
    closed: bool,
    alternatives: usize,
}

pub(super) struct Plan {
    regions: Vec<Region>,
    bundles: Option<Vec<Arc<[u64]>>>,
    directives: Vec<Range<usize>>,
    single_outer: bool,
    budget: usize,
}

pub(super) struct Projection<'a> {
    pub source: &'a [u8],
    plan: &'a Plan,
    last_guard: std::cell::RefCell<Option<(usize, Arc<str>)>>,
}

impl Plan {
    pub(super) fn new(
        language: Language,
        source: &[u8],
        budget: usize,
        cancel: &Cancellation,
    ) -> Result<Option<Self>> {
        if !matches!(
            language,
            Language::C | Language::Cpp | Language::CSharp | Language::Swift
        ) {
            return Ok(None);
        }
        if memchr::memchr(b'#', source).is_none() {
            return Ok(None);
        }
        let directives = match directives::scan(source, budget, cancel) {
            Ok(directives) => directives,
            // An oversized conditional plan must not discard the already
            // parsed declarations of an amalgamation. The caller retains
            // the original tree and marks recovery as partial.
            Err(e)
                if e.kind == ErrorKind::Limit
                    && matches!(language, Language::C | Language::Cpp) =>
            {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        if directives.is_empty() {
            return Ok(None);
        }
        let mut plan = Self {
            regions: Vec::new(),
            bundles: None,
            directives: Vec::new(),
            single_outer: true,
            budget,
        };
        let native = matches!(language, Language::C | Language::Cpp);
        let mut stack: Vec<Frame> = Vec::new();
        let mut guard = Arc::new(Expr::Constant(true));
        let mut start = 0;
        for directive in directives {
            cancel.check()?;
            // Masking erases the distinction between one enclosing frame
            // and separate or competing top-level branches.
            if stack.is_empty() && !plan.directives.is_empty()
                || stack.len() == 1 && matches!(directive.kind, Kind::ElseIf(_) | Kind::Else)
            {
                plan.single_outer = false;
            }
            plan.regions.push(Region {
                has_code: coverage::has_code(&source[start..directive.range.start], native),
                range: start..directive.range.start,
                guard: Arc::clone(&guard),
                independent_constant: false,
            });
            start = directive.range.end;
            plan.directives.push(directive.range);
            match directive.kind {
                Kind::If(expression) => {
                    if stack.len() >= 128 {
                        return Err(limit("nesting"));
                    }
                    let condition = parse(&expression, 0)?;
                    stack.push(Frame {
                        parent: Arc::clone(&guard),
                        previous: Arc::clone(&condition),
                        closed: false,
                        alternatives: 1,
                    });
                    guard = and(guard, condition);
                }
                Kind::ElseIf(expression) => {
                    let frame = stack.last_mut().ok_or_else(unmatched)?;
                    frame.alternatives += 1;
                    if frame.alternatives > 128 {
                        return Err(limit("branch chain"));
                    }
                    if frame.closed {
                        return Err(unmatched());
                    }
                    let condition = parse(&expression, 0)?;
                    guard = and(
                        Arc::clone(&frame.parent),
                        and(not(Arc::clone(&frame.previous)), Arc::clone(&condition)),
                    );
                    frame.previous = Arc::new(Expr::Or(Arc::clone(&frame.previous), condition));
                }
                Kind::Else => {
                    let frame = stack.last_mut().ok_or_else(unmatched)?;
                    if frame.closed {
                        return Err(unmatched());
                    }
                    frame.closed = true;
                    guard = and(Arc::clone(&frame.parent), not(Arc::clone(&frame.previous)));
                }
                Kind::End => {
                    guard = stack.pop().ok_or_else(unmatched)?.parent;
                }
            }
        }
        if !stack.is_empty() {
            return Err(unmatched());
        }
        plan.regions.push(Region {
            has_code: coverage::has_code(&source[start..], native),
            range: start..source.len(),
            guard,
            independent_constant: false,
        });
        if native {
            if plan.regions.len() > INDIVIDUAL_LIMIT {
                plan.bundles = Some(plan.bundle(cancel)?);
            } else {
                plan.mark_independent_constants(source, cancel)?;
                // Try a compact cover first. Keep room for all independent
                // witnesses when a combined projection is syntactically invalid.
                if plan.regions.len() > 8 {
                    let groups = plan.bundle(cancel)?;
                    let bound = groups.len() + plan.regions.len() * 2;
                    if groups.len() > 2
                        && bound <= 256
                        && bound * (128 + plan.regions.len().div_ceil(64) * 8) <= budget
                    {
                        plan.bundles = Some(groups);
                    }
                }
            }
        }
        Ok(Some(plan))
    }

    pub(super) fn projections<'a>(&'a self, cancel: &'a Cancellation) -> choices::Choices<'a> {
        choices::Choices::new(self, cancel)
    }
}

impl Projection<'_> {
    pub(super) fn before_conditionals(&self, offset: usize) -> bool {
        self.plan.regions[0].range.contains(&offset)
    }

    pub(super) fn header_guard(&self, definition: Node<'_>) -> Option<&str> {
        let first = self.plan.regions.get(1)?;
        if !self.plan.single_outer || !first.range.contains(&definition.start_byte()) {
            return None;
        }
        let Expr::Not(inner) = first.guard.as_ref() else {
            return None;
        };
        let Expr::Atom(atom) = inner.as_ref() else {
            return None;
        };
        let name = atom.strip_prefix("defined(")?.strip_suffix(')')?;
        // The regions before and after the single outer frame are never
        // masked. Only comments may surround the guarded declarations.
        let parent = definition
            .parent()
            .filter(|n| n.kind() == "translation_unit")?;
        let mut cursor = parent.walk();
        let mut content = parent
            .children(&mut cursor)
            .filter(|n| n.kind() != "comment");
        if content.next() != Some(definition) {
            return None;
        }
        let end = self.plan.directives.last()?.start;
        (!content.any(|n| n.end_byte() > end)).then_some(name)
    }

    pub(super) fn condition(&self, node: Node<'_>, limit_bytes: usize) -> Result<Option<String>> {
        let end = node
            .child_by_field_name("header")
            .map(|n| n.end_byte())
            .or_else(|| node.child_by_field_name("body").map(|n| n.start_byte()))
            .unwrap_or_else(|| {
                let mut cursor = node.walk();
                node.named_children(&mut cursor)
                    .find(|n| {
                        matches!(
                            n.kind(),
                            "class_body" | "function_body" | "declaration_list" | "statement_block"
                        )
                    })
                    .map_or(node.end_byte(), |n| n.start_byte())
            });
        self.condition_in(node.start_byte()..end, limit_bytes)
    }

    pub(super) fn at(&self, offset: usize, limit_bytes: usize) -> Result<Option<Arc<str>>> {
        if self.source.get(offset).is_none_or(u8::is_ascii_whitespace) {
            return Ok(None);
        }
        let regions = &self.plan.regions;
        // Adjacent syntax nodes usually share the same guard. Keep at most
        // one bounded spelling, scoped to this immutable projection.
        if let Some((i, guard)) = self.last_guard.borrow().as_ref()
            && regions[*i].range.contains(&offset)
            && guard.len() <= limit_bytes
        {
            return Ok(Some(guard.clone()));
        }
        let i = regions.partition_point(|r| r.range.end <= offset);
        let Some(region) = regions.get(i).filter(|r| r.range.start <= offset) else {
            return Ok(None);
        };
        if matches!(region.guard.as_ref(), Expr::Constant(true)) {
            return Ok(None);
        }
        let mut text = String::new();
        region.guard.describe(&mut text, limit_bytes)?;
        let guard: Arc<str> = text.into();
        self.last_guard.replace(Some((i, guard.clone())));
        Ok(Some(guard))
    }

    fn condition_in(&self, range: Range<usize>, limit_bytes: usize) -> Result<Option<String>> {
        let mut condition = Arc::new(Expr::Constant(true));
        // Regions are non-overlapping and ordered by source byte offset.
        let regions = &self.plan.regions;
        let first = regions.partition_point(|r| r.range.end <= range.start);
        for region in &regions[first..] {
            if region.range.start >= range.end {
                break;
            }
            let start = range.start.max(region.range.start);
            let end = range.end.min(region.range.end);
            if start < end
                && self.source[start..end]
                    .iter()
                    .any(|b| !b.is_ascii_whitespace())
            {
                condition = and(condition, Arc::clone(&region.guard));
            }
        }
        if matches!(condition.as_ref(), Expr::Constant(true)) {
            return Ok(None);
        }
        let mut text = String::new();
        condition.describe(&mut text, limit_bytes)?;
        Ok(Some(text))
    }
}

fn mask(source: &mut [u8]) {
    for byte in source {
        if !matches!(*byte, b'\n' | b'\r') {
            *byte = b' ';
        }
    }
}
fn unmatched() -> Error {
    Error::input(
        "source_syntax_error",
        "unbalanced conditional compilation directives",
        None,
    )
}
fn limit(resource: &str) -> Error {
    Error::new(
        ErrorKind::Limit,
        format!("conditional compilation plan exceeds its bounded workspace: {resource}"),
    )
}

// The native AST visits guards from the inside out. A projection builds the
// same conjunction from the outside in. Normalize pure Boolean guards only:
// arithmetic, macro calls and token comparisons must stay as spelled.
pub(super) fn conjunction(raw: &str) -> Option<String> {
    if raw.len() > 2048
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" \t()_!&|".contains(&b))
    {
        return None;
    }
    let tree = syntax::parse(raw, 0).ok()?;
    let mut pending = vec![tree.as_ref()];
    while let Some(node) = pending.pop() {
        match node {
            Expr::Atom(a) => {
                let id = a
                    .strip_prefix("defined(")
                    .and_then(|n| n.strip_suffix(')'))
                    .unwrap_or(a);
                if id.is_empty() || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
                    return None;
                }
            }
            Expr::Or(a, b) | Expr::And(a, b) => pending.extend([a.as_ref(), b.as_ref()]),
            Expr::Not(a) => pending.push(a),
            Expr::Constant(_) => return None,
        }
    }
    let mut stack = vec![tree.as_ref()];
    let mut terms = Vec::new();
    while let Some(node) = stack.pop() {
        if let Expr::And(left, right) = node {
            stack.extend([left.as_ref(), right.as_ref()]);
            continue;
        }
        let mut text = String::new();
        node.describe(&mut text, 2048).ok()?;
        terms.push(text);
    }
    terms.sort_unstable();
    terms.dedup();
    Some(if terms.len() == 1 {
        terms.pop()?
    } else {
        format!("({})", terms.join(") && ("))
    })
}
