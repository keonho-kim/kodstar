// Purpose: Identify CSS custom property definitions and literal var() dependencies without evaluating styles.
// Pattern: Streaming token scanner.
// Usage: Stylesheets and inline styles use the same lexical rules.
// Related: crates/kodstar-core/src/infrastructure/formats/contracts.rs, crates/kodstar-core/src/infrastructure/parse/framework/ui.rs.

use super::{Contract, Result, Space, SymbolKind};
use crate::Cancellation;

/// Ignore comments and quoted strings. Offsets are original UTF-8 byte ranges.
/// A declaration remains the owner of references only until the next delimiter.
pub(crate) fn tokens(
    text: &str,
    cancel: &Cancellation,
    mut emit: impl FnMut(&str, usize, Option<usize>, bool) -> Result<()>,
) -> Result<()> {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut owner = None;
    let mut start = true;
    let mut variable = false;
    while i < bytes.len() {
        if i.is_multiple_of(1024) {
            cancel.check()?;
        }
        let rest = &bytes[i..];
        match bytes[i] {
            b'/' if rest.starts_with(b"/*") => {
                let Some(end) = memchr::memmem::find(&rest[2..], b"*/") else {
                    break;
                };
                i += end + 4;
                continue;
            }
            q @ (b'\'' | b'"') => {
                i += 1;
                while i < bytes.len() {
                    let ch = bytes[i];
                    i += 1;
                    if ch == b'\\' {
                        i += 1;
                    } else if ch == q {
                        break;
                    }
                }
                start = false;
                variable = false;
                continue;
            }
            b';' | b'{' | b'}' => {
                owner = None;
                start = true;
                variable = false;
            }
            b'v' if rest.starts_with(b"var(") && (i == 0 || !ident(bytes[i - 1])) => {
                i += 4;
                variable = true;
                start = false;
                continue;
            }
            b'-' if rest.starts_with(b"--") && (variable || start) => {
                let offset = i;
                i += 2;
                while i < bytes.len() && ident(bytes[i]) {
                    i += 1;
                }
                if i > offset + 2 && i - offset <= 256 && bytes.get(i).is_none_or(|b| b.is_ascii())
                {
                    let key = &text[offset..i];
                    if start && bytes[i..].trim_ascii_start().first() == Some(&b':') {
                        emit(key, offset, None, true)?;
                        owner = Some(offset);
                    } else if variable
                        && matches!(bytes[i..].trim_ascii_start().first(), Some(b')' | b','))
                    {
                        emit(key, offset, owner, false)?;
                    }
                }
                variable = false;
                start = false;
                continue;
            }
            b if b.is_ascii_whitespace() => {}
            _ => {
                start = false;
                variable = false;
            }
        }
        i += 1;
    }
    Ok(())
}

fn ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')
}

impl Contract<'_> {
    pub(super) fn css(&mut self) -> Result<()> {
        let mut current = None;
        tokens(
            self.source,
            self.cancel,
            |name, start, owner, declaration| {
                let span = self.lines.span(start, start + name.len());
                let key = Space::Token.key(name);
                if declaration {
                    current = Some((start, self.define(name, key, SymbolKind::Field, span)?));
                } else {
                    let id = current
                        .filter(|(at, _)| Some(*at) == owner)
                        .map_or(0, |(_, id)| id);
                    self.reference(id, key, span)?;
                }
                Ok(())
            },
        )
    }
}
