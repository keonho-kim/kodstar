// Purpose: 대형 C 번역 단위를 완결된 최상위 선언 경계에서 분할하고 조건과 원문 위치를 보존한다.
// Pattern: Streaming Parser.
// Usage: extraction이 단일 복구 작업 공간을 초과하는 C 입력에 사용한다.
// Related: crates/kodstar-core/src/infrastructure/parse/extraction.rs, crates/kodstar-core/src/domain/facts/rebase.rs.

mod guards;
mod project;
use super::tokens::{directive_end, token_end};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Result, SourceNote},
    facts::{Fact, append, rebase},
    source::SourceSpan,
};
use crate::infrastructure::parse::{ParseSession, ParseSyntax, file_root};
use std::path::Path;

#[derive(Clone, Copy, Default)]
struct Depth {
    braces: i32,
    brackets: i32,
    parens: i32,
    function: bool,
    pending: bool,
    last: u8,
}

impl Depth {
    fn boundary(self) -> bool {
        !self.pending && self.braces == 0 && self.brackets == 0 && self.parens == 0
    }

    fn advance(&mut self, token: u8) {
        self.pending = true;
        match token {
            b'(' => self.parens += 1,
            b')' => self.parens -= 1,
            b'[' => self.brackets += 1,
            b']' => self.brackets -= 1,
            b'{' => {
                if self.braces == 0 {
                    self.function = self.last == b')';
                }
                self.braces += 1;
            }
            b'}' => {
                self.braces -= 1;
                if self.braces == 0 && self.function {
                    self.pending = false;
                }
            }
            b';' if self.braces == 0 && self.parens == 0 && self.brackets == 0 => {
                self.pending = false
            }
            _ => {}
        }
        self.last = token;
    }
}

struct Branch {
    entry: Depth,
    prefix: usize,
    clean: bool,
}

impl ParseSession {
    pub(in crate::infrastructure::parse) fn extract_windows(
        &mut self,
        syntax: ParseSyntax<'_>,
        path: &Path,
        source: &[u8],
        cancel: &Cancellation,
        emit: &mut dyn FnMut(Fact) -> Result<()>,
    ) -> Result<()> {
        file_root(path, source, emit)?;
        let active =
            crate::infrastructure::parse::conditional::directives::inactive(source, cancel)?;
        let source = active.as_ref();
        let guards = guards::Ranges::read(source, self.fact_limit, cancel)?;
        let mut conditions = std::collections::HashMap::<String, String>::new();
        let mut deliver = |mut fact: Fact| {
            let guard = match &mut fact {
                Fact::Definition(d) => d.condition.as_mut(),
                Fact::Use(u) => u.condition.as_mut(),
                Fact::Binding(b)
                    if matches!(
                        b.kind,
                        "native_macro_definition" | "native_macro_object" | "native_macro_undef"
                    ) =>
                {
                    b.type_name.as_mut()
                }
                _ => None,
            };
            if let Some(value) = guard
                && value.len() <= 512
            {
                if let Some(normal) = conditions.get(value) {
                    value.clone_from(normal);
                } else if let Some(normal) =
                    crate::infrastructure::parse::conditional::conjunction(value)
                {
                    if conditions.len() >= 128 {
                        conditions.clear();
                    }
                    let raw = std::mem::replace(value, normal);
                    conditions.insert(raw, value.clone());
                }
            }

            if let Fact::Binding(b) = &fact
                && let Some(proof) = guards.binding(b, source.len())
            {
                emit(Fact::Binding(proof))?;
            }
            emit(fact)
        };
        let emit = &mut deliver;
        let mut state = WindowState::default();
        let mut start = 0;
        let mut line = 1;
        let mut seen = false;
        let mut prior = false;
        let mut depth = Depth::default();
        let mut branches = Vec::<Branch>::new();
        let mut prefix = Vec::new();

        let mut at = 0;
        let mut next_check = 0;
        // Keep branches local: a single conditional operand should not
        // force re-parsing all the unrelated declarations around it.
        let target = (self.fact_limit / 48).clamp(16384, 65536);
        let mut limit = false;
        // Only replay the enclosing conditional directives. Copying definitions
        // here would give the same macro two identities at different sites.
        while at < source.len() {
            if at >= next_check {
                cancel.check()?;
                next_check = at + 1024;
            }
            let b = source[at];
            if let Some(end) = directive_end(source, at) {
                let raw = &source[at..end];
                let word = raw[1..]
                    .trim_ascii_start()
                    .split(|c| !c.is_ascii_alphabetic())
                    .next()
                    .unwrap_or_default();
                match word {
                    b"if" | b"ifdef" | b"ifndef" => {
                        if branches.len() >= 128 || prefix.len() + raw.len() > self.fact_limit / 8 {
                            limit = true;
                            break;
                        }
                        branches.push(Branch {
                            entry: depth,
                            prefix: prefix.len(),
                            clean: depth.boundary(),
                        });
                        prefix.extend_from_slice(raw);
                        prefix.push(b'\n');
                    }
                    b"elif" | b"else" => {
                        let Some(frame) = branches.last_mut() else {
                            limit = true;
                            break;
                        };
                        if prefix.len() + raw.len() > self.fact_limit / 8 {
                            limit = true;
                            break;
                        }
                        frame.clean &= depth.boundary();
                        depth = frame.entry;
                        prefix.extend_from_slice(raw);
                        prefix.push(b'\n');
                    }
                    b"endif" => {
                        let Some(frame) = branches.pop() else {
                            limit = true;
                            break;
                        };
                        prefix.truncate(frame.prefix);
                    }
                    b"include" | b"define" => seen = true,
                    _ => {}
                }
                at = end;
                continue;
            }
            if let Some(end) = token_end(source, at) {
                if b != b'/' {
                    depth.advance(b'"');
                }
                at = end;
                continue;
            }
            at += 1;
            if !b.is_ascii_whitespace() {
                depth.advance(b);
                continue;
            }
            if b != b'\n'
                || at - start < target
                || !depth.boundary()
                || !branches.iter().all(|b| b.clean)
                || at == source.len()
            {
                continue;
            }
            let body = &source[start..at];
            let window = Window {
                start,
                line,
                prior,
                body,
                closing: branches.len(),
            };
            window.extract(self, syntax, path, &mut state, cancel, emit)?;
            start = at;
            line += memchr::memchr_iter(b'\n', body).count();
            prior = seen;
            state.unit.clear();
            state.unit.extend_from_slice(&prefix);
        }
        if limit || !branches.is_empty() {
            // Unmatched directives remain in the input. Never synthesize a
            // missing closing guard at EOF.
            let pos = SourceSpan::at(source, at, at);
            self.partial.get_or_insert(pos);
        }
        let last = Window {
            start,
            line,
            prior,
            body: &source[start..],
            closing: 0,
        };
        last.extract(self, syntax, path, &mut state, cancel, emit)
    }
}

#[derive(Default)]
struct WindowState {
    unit: Vec<u8>,
    maximum: u32,
    lexicon: project::Lexicon,
}

struct Window<'a> {
    start: usize,
    line: usize,
    prior: bool,
    body: &'a [u8],
    closing: usize,
}

impl Window<'_> {
    fn extract(
        &self,
        session: &mut ParseSession,
        syntax: ParseSyntax<'_>,
        path: &Path,
        state: &mut WindowState,
        cancel: &Cancellation,
        emit: &mut dyn FnMut(Fact) -> Result<()>,
    ) -> Result<()> {
        let WindowState {
            unit,
            maximum,
            lexicon,
        } = state;
        let prefix = unit.len();
        let lines = memchr::memchr_iter(b'\n', unit).count();
        let mut origin = SourceSpan::at(&[], 0, 0);
        origin.start_byte = self.start - prefix;
        origin.line = self.line - lines;
        unit.extend_from_slice(self.body);
        let end = unit.len();
        for _ in 0..self.closing {
            unit.extend_from_slice(b"#endif\n");
        }
        let mut pieces = Vec::new();
        let mut sites = lexicon.project(unit, session.fact_limit, &mut pieces, cancel)?;
        let fragments = super::expansion::Expansion::fragments(unit, &pieces, session.fact_limit);
        let input = fragments
            .as_ref()
            .map_or(unit.as_slice(), |f| f.bytes.as_slice());
        let coordinates = crate::infrastructure::parse::walk::Origin {
            base: origin.start_byte,
            prior_directives: self.prior,
            fragments: fragments.as_ref(),
        };
        let offset = *maximum;
        let prev = session.partial.take();
        let saved = std::mem::take(&mut session.notes);
        session.reset_syntax();
        session.selection = None;
        let result =
            session.extract_unit(syntax, path, input, coordinates, cancel, &mut |mut item| {
                if let Some(exp) = &fragments {
                    rebase::restore(&mut item, |s| exp.original(s))?;
                }
                if append::span(&item).is_some_and(|s| s.start_byte < prefix || s.start_byte >= end)
                {
                    return Ok(());
                }
                project::own(&mut sites, &item);
                if rebase::fact(&mut item, offset, 0, origin, maximum)? {
                    emit(item)?;
                }
                Ok(())
            });
        session.remap_partial(prev, |mut span| {
            if let Some(exp) = &fragments {
                span = exp.original(span);
            }
            rebase::position(&mut span, origin);
            span
        });
        let local = std::mem::replace(&mut session.notes, saved);
        for mut note in local {
            if let SourceNote::RecoveredDiscard(row) | SourceNote::MacroFragment(row) = &mut note {
                *row += origin.line - 1;
            }
            session.notes.push(note);
        }
        result?;
        for site in sites {
            let mut fact = Fact::Use(site);
            rebase::fact(&mut fact, offset, 0, origin, maximum)?;
            emit(fact)?;
        }
        Ok(())
    }
}
