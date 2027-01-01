// Purpose: 대형 C 소스의 선언·문장 조각을 원본 바이트 좌표에서 투영하고 매크로 참조를 보존한다.
// Pattern: Source Projection.
// Usage: 선언 윈도가 순서대로 지시문을 전달하고 이름별 충돌 시 투영을 중단한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/preprocessor/fragments.rs, crates/kodstar-core/src/infrastructure/parse/cxx/windows.rs.

use super::{directive_end, token_end};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::Result,
    facts::{Fact, SyntaxUse},
    relations::RelationKind,
    source::SourceSpan,
};
use crate::infrastructure::parse::cxx::{
    preprocessor::{Definition, fragments::Role},
    tokens::call_end,
};
use smol_str::SmolStr;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Lexicon {
    roles: HashMap<SmolStr, Role>,
}

fn end_of_word(s: &[u8]) -> usize {
    s.iter()
        .position(|b| !b.is_ascii_alphanumeric() && *b != b'_')
        .unwrap_or(s.len())
}

impl Lexicon {
    fn directive(&mut self, line: &[u8], limit: usize) {
        let raw = line[1..].trim_ascii_start();
        let (word, tail) = raw.split_at(end_of_word(raw));
        let tail = tail.trim_ascii_start();
        let key = &tail[..end_of_word(tail)];
        if key.is_empty() || key.len() > 128 || !matches!(word, b"undef" | b"define") {
            return;
        }
        let Ok(name) = std::str::from_utf8(key) else {
            return;
        };
        if word == b"undef" {
            self.roles.remove(name);
            return;
        }
        if self.roles.len() >= limit / 192 && !self.roles.contains_key(name) {
            return;
        }
        let class = Definition::read(line, name)
            .as_ref()
            .map(Role::from_definition)
            .unwrap_or(Role::Unknown);
        if let Some(existing) = self.roles.get_mut(name) {
            let compatible = matches!(
                (&*existing, &class),
                (
                    Role::Empty,
                    Role::Piece(_) | Role::Qualifier | Role::Fallthrough
                ) | (Role::EmptyCall, Role::Statement | Role::Argument)
            );
            if compatible {
                *existing = class;
            } else if class != *existing
                && !matches!(
                    (&*existing, &class),
                    (
                        Role::Piece(_) | Role::Qualifier | Role::Fallthrough,
                        Role::Empty
                    ) | (Role::Statement | Role::Argument, Role::EmptyCall)
                )
            {
                *existing = Role::Unknown;
            }
        } else {
            self.roles.insert(name.into(), class);
        }
    }

    pub(super) fn project(
        &mut self,
        src: &mut [u8],
        limit: usize,
        pieces: &mut Vec<(std::ops::Range<usize>, SmolStr)>,
        cancel: &Cancellation,
    ) -> Result<Vec<SyntaxUse>> {
        let mut sites = Vec::new();
        let mut at = 0;
        let mut next = 0;
        while at < src.len() {
            if at >= next {
                cancel.check()?;
                next = at + 2048;
            }
            if let Some(end) = directive_end(src, at) {
                self.directive(&src[at..end], limit);
                at = end;
                continue;
            }
            if let Some(end) = token_end(src, at) {
                at = end;
                continue;
            }
            let start = at;
            let width = end_of_word(&src[at..]);
            if width == 0 {
                at += 1;
                continue;
            }
            at += width;
            if !(2..=128).contains(&width) || sites.len() >= limit / 512 {
                continue;
            }
            let Ok(name) = std::str::from_utf8(&src[start..at]) else {
                continue;
            };
            if name == "__cdecl" && src[..start].trim_ascii_end().last() == Some(&b'*') {
                src[start..at].fill(b' ');
                continue;
            }
            if name == "__attribute__"
                && let Some(end) = call_end(src, at, cancel)?
                && src[at..end].trim_ascii().starts_with(b"((aligned(")
                && src[at..end]
                    .trim_ascii()
                    .strip_prefix(b"((aligned(")
                    .and_then(|s| s.strip_suffix(b")))"))
                    .is_some_and(|v| !v.is_empty() && v.iter().all(u8::is_ascii_digit))
            {
                for c in &mut src[start..end] {
                    if *c != b'\n' {
                        *c = b' '
                    }
                }
                at = end;
                continue;
            }
            let Some(role) = self.roles.get(name) else {
                continue;
            };
            if matches!(role, Role::Unknown | Role::EmptyCall) {
                continue;
            }
            let expression = format!("@native-macro:{name}");
            match role {
                Role::Fallthrough => {
                    src[start..at].fill(b' ');
                    src[start] = b';';
                }
                Role::Qualifier => {
                    if src[at..]
                        .trim_ascii_start()
                        .first()
                        .is_none_or(|c| !c.is_ascii_alphabetic() && *c != b'_')
                    {
                        continue;
                    }
                    src[start..at].fill(b' ');
                }
                Role::Piece(piece) => {
                    pieces.push((start..at, piece.clone()));
                }
                Role::Empty
                    if name.bytes().any(|b| b.is_ascii_lowercase())
                        && name.contains('_')
                        && src[at..].trim_ascii_start().first() != Some(&b'(') =>
                {
                    src[start..at].fill(b' ');
                }
                Role::Assign
                | Role::Argument
                | Role::Statement
                | Role::Pointer
                | Role::Stringify => {
                    let Some(end) = call_end(&src[..src.len().min(at + 16384)], at, cancel)? else {
                        continue;
                    };
                    let Some(close) = src[at..end]
                        .iter()
                        .rposition(|c| *c == b')')
                        .map(|i| i + at)
                    else {
                        continue;
                    };
                    let Some(open) = src[at..close]
                        .iter()
                        .position(|c| *c == b'(')
                        .map(|i| i + at)
                    else {
                        continue;
                    };
                    let inner = &src[open + 1..close];
                    let arg = inner.trim_ascii();
                    match role {
                        Role::Assign if !arg.is_empty() && end_of_word(arg) == arg.len() => {
                            src[start..=open].fill(b' ');
                            src[close] = b';';
                        }
                        Role::Pointer => {
                            let Some(comma) = inner.iter().position(|b| *b == b',') else {
                                continue;
                            };
                            let ty = inner[..comma].trim_ascii();
                            if !ty.ends_with(b"*") || end_of_word(ty) + 1 != ty.len() {
                                continue;
                            }
                            src[start..=open + 1 + comma].fill(b' ');
                            src[close] = b' ';
                        }
                        Role::Stringify => {
                            let Some(comma) = inner.iter().position(|b| *b == b',') else {
                                continue;
                            };
                            let op = inner[..comma].trim_ascii();
                            if op.is_empty() || !op.iter().all(|c| b"->+*/=%|^&<".contains(c)) {
                                continue;
                            }
                            src[open + 1..open + 1 + comma].fill(b' ');
                            src[open + 1] = b'0';
                            continue;
                        }
                        Role::Argument
                            if arg.ends_with(b"=") && !arg.ends_with(b"==")
                                || arg.ends_with(b";") =>
                        {
                            src[start..=open].fill(b' ');
                            src[close] = b' ';
                        }
                        Role::Statement if arg.starts_with(b"return ") => {
                            src[start..=open].fill(b' ');
                            src[close] = b';';
                        }
                        Role::Statement
                            if arg.starts_with(b"(")
                                && arg.ends_with(b")")
                                && src[close + 1..].first() == Some(&b'\n') =>
                        {
                            src[start..=open].fill(b' ');
                            src[close] = b';';
                        }
                        _ => continue,
                    }
                }
                _ => continue,
            }
            sites.push(SyntaxUse {
                source: 0,
                scope: 0,
                expression,
                relation: RelationKind::References,
                span: SourceSpan::at(src, start, at),
                condition: None,
                type_only: false,
            });
        }
        Ok(sites)
    }
}

pub(super) fn own(sites: &mut [SyntaxUse], fact: &Fact) {
    if let Fact::Definition(d) = fact
        && d.local_id != 0
    {
        let start = sites.partition_point(|u| u.span.start_byte < d.span.start_byte);
        for u in sites[start..]
            .iter_mut()
            .take_while(|u| u.span.start_byte < d.span.end_byte)
        {
            u.source = d.local_id;
            u.scope = d.scope;
            u.condition = d.condition.clone();
        }
    }
}
