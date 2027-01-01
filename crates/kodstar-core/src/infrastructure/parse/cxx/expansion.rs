// Purpose: 파일 안에서 확인한 매크로 치환과 원문 위치 대응을 한 번의 구문 분석에 적용한다.
// Pattern: Bounded Source Projection.
// Usage: 추출 진입점에서 C/C++ 원본 트리와 함께 요청하고 사실을 원문에 복원한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/expansion/replacements.rs, crates/kodstar-core/src/infrastructure/parse/extraction.rs.

mod replacements;
use super::super::{
    Context, Extractor,
    cxx::tokens::{call_end, directive_end, token_end},
    span,
};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::Result,
    facts::{Fact, Scope},
    relations::RelationKind,
    source::lines::Lines,
};
use std::ops::Range;
use tree_sitter::{Node, Tree};

struct Site<'a> {
    name: &'a str,
    original: Range<usize>,
    projected: Range<usize>,
}
pub(in crate::infrastructure::parse) struct Expansion<'a> {
    pub(in crate::infrastructure::parse) bytes: Vec<u8>,
    sites: Vec<Site<'a>>,
    lines: Lines,
}

pub(in crate::infrastructure::parse) fn prepare<'a>(
    tree: &Tree,
    source: &'a [u8],
    budget: usize,
    cancel: &Cancellation,
) -> Result<Option<Expansion<'a>>> {
    if source.len() > budget || memchr::memmem::find(source, b"define").is_none() {
        return Ok(None);
    }
    let mut rules = replacements::Rules::default();
    let mut sites = Vec::new();
    let mut bytes = Vec::new();
    let mut copied = 0;
    let mut at = 0;
    let mut remaining = budget / 2;
    let mut next_check = 0;
    while at < source.len() {
        let start = at;
        if start >= next_check {
            cancel.check()?;
            next_check = start + 1024;
        }
        if let Some(end) = token_end(source, start) {
            at = end;
            continue;
        }
        if let Some(end) = directive_end(source, start) {
            cancel.check()?;
            if !rules.directive(tree, source, start, end, budget / 4) {
                return Ok(None);
            }
            at = end;
            continue;
        }
        if !source[at].is_ascii_alphanumeric() && source[at] != b'_' {
            at += 1;
            continue;
        }
        while at < source.len() && (source[at].is_ascii_alphanumeric() || source[at] == b'_') {
            at += 1;
        }
        if at - start > 256 || rules.empty() {
            continue;
        }
        let Ok(name) = std::str::from_utf8(&source[start..at]) else {
            continue;
        };
        if !rules.known(name) {
            continue;
        }
        let lookahead = &source[..source.len().min(at + 4096)];
        let Some(end) = call_end(lookahead, at, cancel)? else {
            continue;
        };
        let Ok(tail) = std::str::from_utf8(&source[at..end]) else {
            continue;
        };
        let args = tail.trim_ascii();
        if !args.starts_with('(') || args.contains(['\n', '\r']) {
            continue;
        }
        let Some((whole_call, replacement)) = rules.replace(tree, source, start, name, args) else {
            continue;
        };
        let finish = if whole_call {
            end - (tail.len() - tail.trim_ascii_end().len())
        } else {
            at
        };
        let Some(rest) = remaining.checked_sub(replacement.len() + 128) else {
            return Ok(None);
        };
        remaining = rest;
        if sites.is_empty() {
            bytes.reserve(source.len());
        }
        bytes.extend_from_slice(&source[copied..start]);
        let offset = bytes.len();
        bytes.extend_from_slice(replacement.as_bytes());
        sites.push(Site {
            name,
            original: start..finish,
            projected: offset..bytes.len(),
        });
        copied = finish;
        at = finish;
    }
    if sites.is_empty() {
        return Ok(None);
    }
    let Some(lines) = Lines::new(source, budget / 4) else {
        return Ok(None);
    };
    bytes.extend_from_slice(&source[copied..]);
    Ok(Some(Expansion {
        bytes,
        sites,
        lines,
    }))
}

impl<'a> Expansion<'a> {
    pub(super) fn fragments(
        source: &'a [u8],
        pieces: &[(Range<usize>, smol_str::SmolStr)],
        budget: usize,
    ) -> Option<Self> {
        if pieces.is_empty() {
            return None;
        }
        let lines = Lines::new(source, budget / 4)?;
        let mut sites = Vec::with_capacity(pieces.len());
        let mut bytes = Vec::with_capacity(source.len());
        let mut copied = 0;
        for (original, text) in pieces {
            bytes.extend_from_slice(&source[copied..original.start]);
            let start = bytes.len();
            bytes.extend_from_slice(text.as_bytes());
            let name = std::str::from_utf8(&source[original.clone()]).ok()?;
            sites.push(Site {
                name,
                original: original.clone(),
                projected: start..bytes.len(),
            });
            copied = original.end;
        }
        bytes.extend_from_slice(&source[copied..]);
        Some(Self {
            bytes,
            sites,
            lines,
        })
    }

    fn site(&self, at: usize) -> Option<&Site<'_>> {
        let i = self.sites.partition_point(|s| s.projected.end <= at);
        self.sites.get(i).filter(|s| s.projected.contains(&at))
    }
    pub(in crate::infrastructure::parse) fn contains(&self, at: usize) -> bool {
        self.site(at).is_some()
    }
    pub(in crate::infrastructure::parse) fn offset(&self, at: usize, end: bool) -> usize {
        let index = self.sites.partition_point(|s| s.projected.end <= at);
        if let Some(site) = self.sites.get(index)
            && at >= site.projected.start
        {
            if end && at > site.projected.start {
                return site.original.end;
            }
            return site.original.start;
        }
        if index == 0 {
            return at;
        }
        let last = &self.sites[index - 1];
        last.original.end + (at - last.projected.end)
    }
    pub(in crate::infrastructure::parse) fn original(
        &self,
        pos: crate::domain::source::SourceSpan,
    ) -> crate::domain::source::SourceSpan {
        self.lines.span(
            self.offset(pos.start_byte, false),
            self.offset(pos.end_byte, true),
        )
    }
}

impl Extractor<'_> {
    // Several generated calls can share the same physical source range. A
    // child scope keeps each argument signature paired with its own call.
    pub(in crate::infrastructure::parse) fn expansion_scope(
        &mut self,
        parent: &Context,
        callee: Node<'_>,
    ) -> Result<Context> {
        let mut child = parent.clone();
        child.scope = self.allocate()?;
        (self.emit)(Fact::Scope(Scope {
            local_id: child.scope,
            parent: Some(parent.scope),
            span: span(callee),
        }))?;
        Ok(child)
    }

    pub(super) fn expansion_reference(&mut self, node: Node<'_>, context: &Context) -> Result<()> {
        if matches!(
            node.kind(),
            "function_definition"
                | "call_expression"
                | "function_declarator"
                | "parenthesized_expression"
        ) && let Some(site) = self.expansion.and_then(|v| v.site(node.start_byte()))
            && node.start_byte() == site.projected.start
        {
            let mut location = span(node);
            location.end_byte = site.projected.end;
            self.usage(
                context,
                format!("@native-macro:{}", site.name),
                RelationKind::References,
                location,
            )?;
        }
        Ok(())
    }
}
