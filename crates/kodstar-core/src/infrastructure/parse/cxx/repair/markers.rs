// Purpose: native 매크로의 선언 수식어·독립 구문 경계를 원본 위치를 유지해 표시.
// Pattern: Source Adapter.
// Usage: parser가 구문 실패나 전역 매크로 함수 형태를 발견하면 호출.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/tokens.rs, crates/kodstar-core/src/infrastructure/parse/mod.rs.

use super::super::tokens::{
    block_macro, call_end, continues_expression, control_keyword, declaration_after, directive_end,
    macro_name, parameter_tail, previous_word, standalone, statement_boundary, tail, token_end,
};
use super::headers::{SyntaxContext, context as macro_context};
use super::ranges::contains;
use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, ErrorKind, Result};
use std::collections::HashSet;
use std::ops::Range;
use tree_sitter::Tree;

pub(super) const MODIFIER: u8 = 0x1f;

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
pub(super) struct Marker {
    pub offset: usize,
    pub byte: u8,
}

pub(super) fn prepare(
    tree: &Tree,
    source: &[u8],
    original: &[u8],
    limit: usize,
    cancel: &Cancellation,
) -> Result<Vec<Marker>> {
    let mut evidence = super::evidence::collect(tree, source, limit, cancel)?;
    // Markers change the first byte of a word. Compare type and macro
    // evidence by original spelling, but functions by the current input.
    evidence
        .types
        .sort_unstable_by(|a, b| original[a.clone()].cmp(&original[b.clone()]));
    let marked: HashSet<_> = evidence
        .macros
        .iter()
        .filter(|r| source.get(r.start) == Some(&b'@'))
        .map(|r| &original[r.clone()])
        .collect();
    evidence.functions.retain(|(name, kind)| {
        let known = |target: &Range<usize>| marked.contains(&source[target.clone()]);
        let declared_type = named(&evidence.types, original, &original[kind.clone()]);
        let macro_call = known(name) && !declared_type;
        let shadow = !declared_type
            && standalone(source, kind.start)
            && macro_name(&source[kind.clone()])
            && (known(kind) || macro_call);
        if shadow {
            evidence.structural.push(kind.start);
        }
        !shadow && !macro_call
    });
    drop(marked);
    let macros: HashSet<_> = std::mem::take(&mut evidence.macros)
        .into_iter()
        .map(|r| &original[r])
        .collect();
    evidence
        .functions
        .sort_unstable_by(|(a, _), (b, _)| source[a.clone()].cmp(&source[b.clone()]));
    let output: Vec<Marker> = std::mem::take(&mut evidence.modifiers)
        .into_iter()
        .map(|offset| modifier_marker(source, offset))
        .chain(
            evidence
                .structural
                .iter()
                .copied()
                .map(|offset| Marker { offset, byte: b'@' }),
        )
        .chain(evidence.suffixes.iter().copied().map(|offset| Marker {
            offset,
            byte: MODIFIER,
        }))
        .collect();
    let mut selection = Selection {
        tree,
        source,
        original,
        cancel,
        evidence,
        macros,
        output,
    };
    selection.select_nodes()?;
    selection.scan(limit)?;
    Ok(selection.finish())
}

// The selection owns provisional edits for exactly one parsed spelling.
// No borrowed source range survives the next parse.
struct Selection<'a> {
    tree: &'a Tree,
    source: &'a [u8],
    original: &'a [u8],
    cancel: &'a Cancellation,
    evidence: super::evidence::Evidence,
    macros: HashSet<&'a [u8]>,
    output: Vec<Marker>,
}

impl Selection<'_> {
    fn is_function(&self, name: &[u8]) -> bool {
        self.evidence
            .functions
            .binary_search_by(|(range, _)| self.source[range.clone()].cmp(name))
            .is_ok()
    }

    fn select_nodes(&mut self) -> Result<()> {
        let (tree, source, original, cancel) = (self.tree, self.source, self.original, self.cancel);
        let selected = std::mem::take(&mut self.evidence.explicit)
            .into_iter()
            .map(|at| (at, modifier_marker(source, at).byte, false))
            .chain(
                std::mem::take(&mut self.evidence.statements)
                    .into_iter()
                    .map(|at| (at, b'@', true)),
            );
        for (at, mut byte, statement) in selected {
            let context = macro_context(tree, at);
            if context == SyntaxContext::Type {
                byte = MODIFIER;
            }
            let end = source[at..]
                .iter()
                .position(|b| !b.is_ascii_alphanumeric() && *b != b'_')
                .map_or(source.len(), |n| at + n);
            let word = &source[at..end];
            let uppercase = macro_name(word);
            if control_keyword(word) {
                continue;
            }
            if statement && !uppercase && !source[end..].trim_ascii_start().starts_with(b"(") {
                continue;
            }
            let known = self.macros.contains(word);
            if statement && !known && !uppercase && !statement_boundary(source, at) {
                continue;
            }

            if block_macro(source, at, end, cancel)?
                || context != SyntaxContext::Type && tail(source, end, true, cancel)?
            {
                byte = b'@';
            }
            if byte == b'@' && !known && !statement && !uppercase {
                continue;
            }
            if contains(&self.evidence.errors, at)
                && !contains(&self.evidence.protected, at)
                && !self.is_function(word)
            {
                self.output.push(Marker { offset: at, byte });
                if byte == MODIFIER {
                    self.evidence.qualifiers.push(at..end);
                } else {
                    self.macros.insert(&original[at..end]);
                }
            }
        }
        Ok(())
    }

    fn scan(&mut self, limit: usize) -> Result<()> {
        let (source, original, cancel) = (self.source, self.original, self.cancel);
        // The lexical pass visits each byte once. Only preselected structural
        // candidates can be revoked by an expression continuation at this point.
        let provisional: HashSet<_> = self
            .output
            .iter()
            .filter(|m| m.byte == b'@')
            .map(|m| m.offset)
            .collect();
        self.evidence
            .qualifiers
            .sort_unstable_by(|a, b| original[a.clone()].cmp(&original[b.clone()]));
        let mut at = 0;
        let mut next_check = 0;
        while at < source.len() {
            if at >= next_check {
                cancel.check()?;
                next_check = at + 1024;
            }
            let start = at;
            if let Some(end) = directive_end(source, at) {
                at = end;
                continue;
            }
            if self.output.len().saturating_mul(16) > limit {
                return Err(Error::new(
                    ErrorKind::Limit,
                    "native macro marker budget exceeded",
                ));
            }
            if let Some(end) = token_end(source, at) {
                at = end;
                continue;
            }
            let marked = matches!(source[at], b'@' | MODIFIER);
            if !marked && !source[at].is_ascii_alphabetic() && source[at] != b'_' {
                at += 1;
                continue;
            }
            at += 1;
            while source
                .get(at)
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
            {
                at += 1;
            }
            if !marked {
                self.word(start, at, provisional.contains(&start))?;
            }
        }
        Ok(())
    }

    fn word(&mut self, start: usize, at: usize, provisional: bool) -> Result<()> {
        let (tree, source, cancel) = (self.tree, self.source, self.cancel);
        let word = &source[start..at];
        let known_macro = !self.macros.is_empty() && self.macros.contains(word);
        let candidate = known_macro || macro_name(word);
        let qualifier = named(&self.evidence.qualifiers, self.original, word);
        if !candidate && !qualifier {
            return Ok(());
        }
        let prior = previous_word(source, start);
        let conditional_modifier = prior == b"if";
        if conditional_modifier && candidate {
            self.output.retain(|marker| marker.offset != start);
            self.evidence.structural.retain(|offset| *offset != start);
            self.output.push(Marker {
                offset: start,
                byte: MODIFIER,
            });
            return Ok(());
        }
        if candidate && provisional && continues_expression(source, at, cancel)? {
            self.output
                .retain(|marker| marker.offset != start || marker.byte != b'@');
            self.evidence.structural.retain(|offset| *offset != start);
        }
        let line = memchr::memrchr(b'\n', &source[..start]).map_or(0, |n| n + 1);
        let prefix = source[line..start].iter().all(u8::is_ascii_whitespace);
        let previous = source[..start].trim_ascii_end().last().copied();
        // A complete statement inside call parentheses after a closed block
        // can be a recovery handler. Its guard is verified against both definitions.
        if prefix
            && previous == Some(b'}')
            && macro_name(word)
            && super::super::preprocessor::contracts::complete_statement(&source[start..])
            && tail(source, at, false, cancel)?
        {
            self.evidence.structural.push(start);
            self.output.push(Marker {
                offset: start,
                byte: b'@',
            });
            return Ok(());
        }
        if known_macro
            && prefix
            && !contains(&self.evidence.protected, start)
            && !matches!(previous, Some(b')' | b',' | b'(' | b'<'))
            && tail(source, at, true, cancel)?
        {
            self.evidence.structural.push(start);
            self.output.push(Marker {
                offset: start,
                byte: b'@',
            });
            return Ok(());
        }
        if contains(&self.evidence.protected, start) && !conditional_modifier {
            return Ok(());
        }
        if qualifier {
            let mut marker = modifier_marker(source, start);
            let context = macro_context(tree, start);
            if context == SyntaxContext::Type {
                marker.byte = MODIFIER;
            }
            if block_macro(source, start, at, cancel)?
                || known_macro
                    && context != SyntaxContext::Type
                    && tail(source, at, context == SyntaxContext::Declaration, cancel)?
            {
                marker.byte = b'@';
            }
            self.output.push(marker);
            return Ok(());
        }
        if !(known_macro || contains(&self.evidence.errors, start) || conditional_modifier)
            || self.is_function(word)
        {
            return Ok(());
        }
        let context = macro_context(tree, start);
        let dependent_modifier = matches!(prior, b"typename" | b"typedef")
            && source[at..].trim_ascii_start().starts_with(b"(");
        let type_modifier = context == SyntaxContext::Type || dependent_modifier;
        let type_call = type_modifier
            && source[at..].trim_ascii_start().starts_with(b"(")
            && call_end(source, at, cancel)?.is_some_and(|end| {
                source[end..]
                    .trim_ascii_start()
                    .first()
                    .is_some_and(|b| b"*&>,)=;".contains(b))
            });
        if !prefix
            && !conditional_modifier
            && !type_modifier
            && !(known_macro && previous == Some(b')'))
            && !matches!(previous, Some(b'{' | b'}' | b';'))
        {
            return Ok(());
        }
        let semicolon = context != SyntaxContext::Type;
        if conditional_modifier
            || dependent_modifier
            || type_call
            || type_modifier && parameter_tail(source, at)
            || declaration_after(source, at)
            || tail(source, at, semicolon, cancel)?
        {
            self.output.push(Marker {
                offset: start,
                byte: if !block_macro(source, start, at, cancel)?
                    && (conditional_modifier || type_modifier)
                {
                    MODIFIER
                } else {
                    b'@'
                },
            });
        }
        Ok(())
    }

    fn finish(mut self) -> Vec<Marker> {
        let original = self.original;
        self.output.sort_unstable();
        self.output.dedup_by_key(|marker| marker.offset);
        for &offset in &self.evidence.structural {
            if let Ok(index) = self
                .output
                .binary_search_by_key(&offset, |marker| marker.offset)
            {
                self.output[index].byte = b'@';
            }
        }
        for &offset in &self.evidence.suffixes {
            if let Ok(index) = self
                .output
                .binary_search_by_key(&offset, |marker| marker.offset)
            {
                self.output[index].byte = MODIFIER;
            }
        }
        self.output.retain(|marker| {
            if contains(&self.evidence.directives, marker.offset) {
                return false;
            }
            let end = original[marker.offset..]
                .iter()
                .position(|b| !b.is_ascii_alphanumeric() && *b != b'_')
                .map_or(original.len(), |n| marker.offset + n);
            !named(
                &self.evidence.types,
                original,
                &original[marker.offset..end],
            )
        });
        if self.output.iter().any(|marker| marker.byte == b'@') {
            self.output.retain(|marker| marker.byte == b'@');
        }
        self.output
    }
}

fn named(ranges: &[Range<usize>], original: &[u8], name: &[u8]) -> bool {
    ranges
        .binary_search_by(|range| original[range.clone()].cmp(name))
        .is_ok()
}

fn modifier_marker(source: &[u8], offset: usize) -> Marker {
    let end = source[offset..]
        .iter()
        .position(|b| !b.is_ascii_alphanumeric() && *b != b'_')
        .map_or(source.len(), |length| offset + length);
    Marker {
        offset,
        byte: if standalone(source, offset) || declaration_after(source, end) {
            b'@'
        } else {
            MODIFIER
        },
    }
}
