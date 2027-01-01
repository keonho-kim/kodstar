// Purpose: 문자열·주석과 구별한 C 계열 조건부 지시문 경계 읽기.
// Pattern: Lexical Scanner.
// Usage: conditional plan이 원본 바이트에 분기 구간을 생성.
// Related: crates/kodstar-core/src/infrastructure/parse/conditional/mod.rs.

use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, ErrorKind, Result};
use std::ops::Range;

pub(super) enum Kind {
    If(String),
    ElseIf(String),
    Else,
    End,
}
pub(super) struct Directive {
    pub range: Range<usize>,
    pub kind: Kind,
}

pub(super) fn scan(source: &[u8], budget: usize, cancel: &Cancellation) -> Result<Vec<Directive>> {
    let mut output = Vec::new();
    let mut used = 0usize;
    visit(source, cancel, |range, text| {
        append(&mut output, range, text, &mut used, budget)
    })?;
    Ok(output)
}

pub(in crate::infrastructure::parse) fn visit(
    source: &[u8],
    cancel: &Cancellation,
    mut directive: impl FnMut(Range<usize>, &str) -> Result<()>,
) -> Result<()> {
    let mut at = 0;
    let mut next_check = 0;
    while at < source.len() {
        if at >= next_check {
            cancel.check()?;
            next_check = at + 1024;
        }
        let start = at;
        if source[at] == b'#'
            && source[..at]
                .iter()
                .rev()
                .take_while(|&&b| b != b'\n')
                .all(u8::is_ascii_whitespace)
        {
            at += 1;
            let content = at;
            at = directive_end(source, at);
            let text = std::str::from_utf8(&source[content..at]).map_err(|_| {
                Error::input(
                    "source_encoding_error",
                    "invalid conditional directive encoding",
                    None,
                )
            })?;
            directive(start..at, text)?;
        } else if source[at..].starts_with(b"//") {
            // A line splice precedes comment removal. An apparent directive
            // on the following physical line can still be inside the comment.
            loop {
                at += memchr::memchr(b'\n', &source[at..]).unwrap_or(source.len() - at);
                let end = at - usize::from(at > 0 && source[at - 1] == b'\r');
                if at == source.len() || end == 0 || source[end - 1] != b'\\' {
                    break;
                }
                at += 1;
            }
        } else if source[at..].starts_with(b"/*") {
            let close = b"*/";
            at += 2;
            at = memchr::memmem::find(&source[at..], close).map_or(source.len(), |n| at + n + 2);
        } else if matches!(source[at], b'\'' | b'"') {
            at = quoted(source, at);
        } else if source[at..].starts_with(b"R\"") {
            at += 2;
            let open = memchr::memchr(b'(', &source[at..source.len().min(at + 17)]);
            if let Some(length) = open {
                let closing =
                    [b")".as_slice(), &source[at..at + length], b"\"".as_slice()].concat();
                at += length + 1;
                at = memchr::memmem::find(&source[at..], &closing)
                    .map_or(source.len(), |n| at + n + closing.len());
            }
        } else {
            at += 1;
        }
    }
    Ok(())
}

// A disabled arm can contain unmatched braces or even prose. In large
// amalgamations the full condition graph may not fit. Remove only complete
// literal-false arms using the same comment, string and continuation rules.
pub(in crate::infrastructure::parse) fn inactive<'a>(
    source: &'a [u8],
    cancel: &Cancellation,
) -> Result<std::borrow::Cow<'a, [u8]>> {
    let mut output = std::borrow::Cow::Borrowed(source);
    let mut disabled = None;
    let mut nested = 0usize;
    visit(source, cancel, |range, text| {
        let text = text.trim_ascii();
        let word = text
            .split(|c: char| !c.is_ascii_alphabetic())
            .next()
            .unwrap_or("");
        if let Some(begin) = disabled {
            match word {
                "if" | "ifdef" | "ifndef" => nested += 1,
                "endif" if nested > 0 => nested -= 1,
                "elif" | "else" | "endif" if nested == 0 => {
                    if begin < range.start {
                        super::mask(&mut output.to_mut()[begin..range.start]);
                    }
                    disabled = None;
                }
                _ => {}
            }
        } else if word == "if" && text[2..].trim_ascii() == "0" {
            disabled = Some(range.end);
        }
        Ok(())
    })?;
    Ok(output)
}

fn directive_end(source: &[u8], mut at: usize) -> usize {
    while at < source.len() {
        if source[at..].starts_with(b"/*") {
            at += 2;
            at = memchr::memmem::find(&source[at..], b"*/").map_or(source.len(), |n| at + n + 2);
        } else if source[at..].starts_with(b"//") {
            return at + memchr::memchr(b'\n', &source[at..]).unwrap_or(source.len() - at);
        } else if matches!(source[at], b'\'' | b'"') {
            at = quoted(source, at);
        } else if source[at] == b'\n' {
            let previous = at - usize::from(at > 0 && source[at - 1] == b'\r');
            if previous == 0 || source[previous - 1] != b'\\' {
                break;
            }
            at += 1;
        } else {
            at += 1;
        }
    }
    at
}

fn quoted(source: &[u8], mut at: usize) -> usize {
    let quote = source[at];
    let verbatim = at > 0 && source[at - 1] == b'@';
    let count = source[at..].iter().take_while(|b| **b == quote).count();
    if quote == b'"' && count >= 3 {
        at += count;
        return memchr::memmem::find(&source[at..], &vec![quote; count])
            .map_or(source.len(), |n| at + n + count);
    }
    at += 1;
    while at < source.len() {
        if source[at] == quote {
            at += 1;
            if verbatim && source.get(at) == Some(&quote) {
                at += 1;
            } else {
                break;
            }
        } else if !verbatim && source[at] == b'\\' {
            at = (at + 2).min(source.len());
        } else {
            at += 1;
        }
    }
    at
}

fn append(
    output: &mut Vec<Directive>,
    range: Range<usize>,
    text: &str,
    used: &mut usize,
    budget: usize,
) -> Result<()> {
    let text = text.trim();
    let end = text
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(text.len());
    let word = text[..end].to_ascii_lowercase();
    let value = text[end..].trim();
    let value = value.replace("\\\r\n", " ").replace("\\\n", " ");
    let kind = match word.as_str() {
        "if" => Kind::If(value),
        "ifdef" => Kind::If(format!("defined({value})")),
        "ifndef" => Kind::If(format!("!defined({value})")),
        "elif" | "elseif" => Kind::ElseIf(value),
        "else" => Kind::Else,
        "endif" => Kind::End,
        _ => return Ok(()),
    };
    *used = used.saturating_add(text.len() + 256);
    if *used > budget {
        return Err(Error::new(
            ErrorKind::Limit,
            "conditional directive workspace exceeded",
        ));
    }
    output.push(Directive { range, kind });
    Ok(())
}
