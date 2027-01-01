// Purpose: 중첩 블록 양쪽에서 조건별로 상쇄되는 예외 처리 매크로 경계를 찾는다.
// Pattern: Delimiter Matching.
// Usage: 헤더 해석기가 실제 호출 구간과 양쪽 정의를 함께 검증한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/macros/expansion/models.rs, crates/kodstar-core/src/infrastructure/parse/cxx/preprocessor/tokens.rs.

use super::super::tokens::token_end;
use super::{Definition, MAX_BYTES, args, identifier};

// Require a literal block followed immediately by a single complete
// invocation. Never bridge a directive, statement or unclosed literal.
pub(crate) fn following<'a>(source: &'a [u8], name: &str) -> Option<(usize, &'a str)> {
    let bytes = &source[..source.len().min(MAX_BYTES)];
    let mut i = name.len();
    let mut depth = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if let Some(next) = token_end(bytes, i) {
            if depth == 0 && !bytes[i..].starts_with(b"/") {
                return None;
            }
            i = next;
            continue;
        }
        match bytes[i] {
            b'#' => return None,
            b'{' => depth += 1,
            b'}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    let tail = bytes[i + 1..].trim_ascii_start();
                    let offset = bytes.len() - tail.len();
                    let end = tail
                        .iter()
                        .position(|b| !b.is_ascii_alphanumeric() && *b != b'_')?;
                    let label = std::str::from_utf8(&tail[..end]).ok()?;
                    if !identifier(label) || !super::contracts::complete_statement(tail) {
                        return None;
                    }
                    return Some((offset, label));
                }
            }
            _ if depth == 0 => return None,
            _ => {}
        }
        i += 1
    }
    None
}

impl Definition {
    // Return the brace effect (one or zero) of the selected side.
    // A compensating close is valid only for a real __except filter.
    pub(crate) fn exception_boundary(&self, opening: bool) -> Option<bool> {
        let tokens = &self.body;
        if tokens.iter().any(|w| matches!(w.as_str(), "#" | "##")) {
            return None;
        }
        let change = if opening {
            if self.parameters.is_some() {
                return None;
            }
            tokens.first().is_some_and(|w| w == "__try") && tokens.get(1).is_some_and(|w| w == "{")
        } else {
            if self.parameters.as_ref()?.len() != 1 {
                return None;
            }
            tokens.iter().any(|w| w == "__except")
        };
        let mut stack = Vec::new();
        if !opening && change {
            stack.push("}")
        }
        let mut filter = false;
        for (i, t) in tokens.iter().enumerate() {
            match t.as_str() {
                "(" => stack.push(")"),
                "{" => stack.push("}"),
                "[" => stack.push("]"),
                ")" | "]" | "}" if stack.pop() != Some(t.as_str()) => return None,
                "__except" => {
                    if opening || !stack.is_empty() || i == 0 || tokens[i - 1] != "}" || filter {
                        return None;
                    }
                    let (args, n) = args(&tokens[i + 1..])?;
                    if args.is_empty() || tokens.get(i + 1 + n)? != "{" {
                        return None;
                    }
                    filter = true;
                }
                _ => {}
            }
        }
        if opening && change {
            return (stack == ["}"]).then_some(true);
        }
        (stack.is_empty() && filter == change).then_some(change)
    }
}
