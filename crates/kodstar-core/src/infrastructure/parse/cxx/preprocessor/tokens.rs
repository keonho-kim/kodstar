// Purpose: 전처리 토큰과 매크로 인자 경계를 주석·문자열과 구별한다.
// Pattern: Bounded Lexer.
// Usage: 전처리기가 인벤토리에서 검증한 하나의 지시문 또는 호출을 전달한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/preprocessor/mod.rs, crates/kodstar-core/src/infrastructure/parse/cxx/tokens.rs.

use super::super::tokens::token_end;
use super::{MAX_BYTES, MAX_TOKENS, Words};
use smol_str::SmolStr;

const OPERATORS: &[&str] = &[
    "...", "->*", "<<=", ">>=", "<=>", "##", "::", "->", ".*", "&&", "||", "++", "--", "==", "!=",
    ">=", "<=", "<<", ">>", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=",
];

pub(super) fn identifier(word: &str) -> bool {
    word.as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        && word.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

// Words never leave the current analysis. Literal spelling is needed to
// distinguish diagnostic pragmas and to keep punctuation inside a string opaque.
pub(super) fn lex(input: &[u8], invocation: bool) -> Option<Words> {
    let input = if invocation {
        &input[..input.len().min(MAX_BYTES)]
    } else {
        input
    };
    let cap = if invocation {
        MAX_TOKENS
    } else {
        8 * MAX_TOKENS
    };
    let mut at = 0;
    let mut result = Words::new();
    let mut depth = 0usize;
    while at < input.len() {
        let start = at;
        let rest = &input[start..];
        if rest[0].is_ascii_whitespace() {
            at += 1;
            continue;
        }
        if rest.starts_with(b"\\\n") {
            at += 2;
            continue;
        }
        if rest.starts_with(b"\\\r\n") {
            at += 3;
            continue;
        }
        if rest.starts_with(b"//") || rest.starts_with(b"/*") {
            at = token_end(input, at)?;
            if rest.starts_with(b"/*") && !input[start..at].ends_with(b"*/") {
                return None;
            }
            continue;
        }
        if invocation && result.len() == 1 && depth == 0 && rest[0] != b'(' {
            break;
        }
        if result.len() >= cap {
            return None;
        }
        if let Some(end) = token_end(input, at) {
            at = end;
            if at == start + 1 || !matches!(input.get(at - 1), Some(b'"' | b'\'')) {
                return None;
            }
            // A pasted user-defined literal suffix belongs to the literal.
            if input.get(at) == Some(&b'_') {
                while input
                    .get(at)
                    .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
                {
                    at += 1
                }
            }
        } else if rest[0].is_ascii_alphanumeric() || rest[0] == b'_' {
            let numeric = rest[0].is_ascii_digit();
            while let Some(b) = input.get(at) {
                if b.is_ascii_alphanumeric() || *b == b'_' || numeric && *b == b'.' {
                    at += 1
                } else {
                    break;
                }
            }
        } else {
            at += OPERATORS
                .iter()
                .find(|s| rest.starts_with(s.as_bytes()))
                .map_or(1, |s| s.len());
        }
        let value = std::str::from_utf8(&input[start..at]).ok()?;
        if value.len() > 4096 || value.contains('\0') {
            return None;
        }
        result.push(SmolStr::new(value));
        if invocation {
            match value {
                "(" => depth += 1,
                ")" => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    (depth == 0).then_some(result)
}

// Preprocessor commas are protected by parentheses only. Keep empty arguments.
pub(super) fn args(tokens: &[SmolStr]) -> Option<(Vec<Words>, usize)> {
    if tokens.first()?.as_str() != "(" {
        return None;
    }
    let mut depth = 0usize;
    let mut result = Vec::new();
    let mut begin = 1;
    for (i, token) in tokens.iter().enumerate().skip(1) {
        match token.as_str() {
            "(" => depth += 1,
            "," | ")" if depth == 0 => {
                if result.len() >= 64 {
                    return None;
                }
                result.push(tokens[begin..i].to_vec());
                if token == ")" {
                    return Some((result, i + 1));
                }
                begin = i + 1;
            }
            ")" => depth -= 1,
            _ => {}
        }
    }
    None
}
