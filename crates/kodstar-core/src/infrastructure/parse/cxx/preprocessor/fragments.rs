// Purpose: 분리된 C 선언에서 앞선 전처리 정의가 제공한 구문 조각의 역할을 판정한다.
// Pattern: Token Classification.
// Usage: 번역 단위의 어휘 순회가 지시문별로 확인한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/windows/project.rs, crates/kodstar-core/src/infrastructure/parse/cxx/preprocessor/mod.rs.

use super::{Definition, identifier};
use smol_str::SmolStr;

#[derive(PartialEq, Eq, Clone, Debug)]
pub(in crate::infrastructure::parse::cxx) enum Role {
    Empty,
    EmptyCall,
    Fallthrough,
    Qualifier,
    Statement,
    Assign,
    Argument,
    Pointer,
    Stringify,
    Piece(SmolStr),
    Unknown,
}

impl Role {
    pub(in crate::infrastructure::parse::cxx) fn from_definition(definition: &Definition) -> Self {
        let words = &definition.body;
        if let Some(params) = &definition.parameters {
            let Some(first) = params.first() else {
                return Self::Unknown;
            };
            if words.windows(2).any(|w| w[0] == "#" && w[1] == *first) {
                return Self::Stringify;
            }
            if params.len() == 2
                && (words.as_slice() == &params[1..]
                    || words.windows(2).any(|w| w[0] == *first && w[1] == "*")
                        && words.iter().any(|w| w == "sizeof"))
            {
                return Self::Pointer;
            }
            if params.len() != 1 || definition.variadic {
                return Self::Unknown;
            }
            if words.is_empty() {
                return Self::EmptyCall;
            }
            if matches!(words.as_slice(), [a,b,c,d] if identifier(a)&& b=="="&&c==first&&d==";")
                || matches!(words.as_slice(), [a,b,c,d,e] if a=="("&& b=="void"&& c==")" && d==first && e==";")
            {
                return Self::Assign;
            }
            if words == params {
                return Self::Argument;
            }
            if words.first().is_some_and(|s| s == "if")
                && words.last().is_some_and(|s| s == "}")
                && words.contains(first)
            {
                return Self::Statement;
            }
            return Self::Unknown;
        }
        if words.is_empty() {
            return Self::Empty;
        }
        if words.len() == 1
            && matches!(
                &*words[0],
                "const" | "volatile" | "__forceinline" | "inline"
            )
        {
            return Self::Qualifier;
        }
        if words[0] == "__attribute__" || words[0] == "__declspec" {
            if words.iter().any(|w| w == "fallthrough") && words.last().is_some_and(|w| w == ";") {
                return Self::Fallthrough;
            }
            if words
                .iter()
                .any(|w| w == "noinline" || w == "always_inline")
            {
                return Self::Qualifier;
            }
        }
        // Accept only a comma-prefixed parameter or a complete pointer field,
        // declaration or assignment, never an arbitrary replacement program.
        let id = |s: &SmolStr| identifier(s);
        let piece = match words.as_slice() {
            [c, t, p, v, e, z, end]
                if c == "const"
                    && id(t)
                    && p == "*"
                    && id(v)
                    && e == "="
                    && z == "0"
                    && end == ";" =>
            {
                format!("const {t}*{v}=0;")
            }
            [c, v] if c == "," && id(v) => format!(",{v}"),
            [c, t, p, v] if c == "," && p == "*" && id(t) && id(v) => format!(",{t}*{v}"),
            [t, p, v, end] if id(t) && p == "*" && id(v) && end == ";" => format!("{t}*{v};"),
            [t, p, v, eq, a, d, b, end]
                if id(t)
                    && p == "*"
                    && id(v)
                    && eq == "="
                    && id(a)
                    && d == "->"
                    && id(b)
                    && end == ";" =>
            {
                format!("{t}*{v}={a}->{b};")
            }
            [a, d, b, eq, v, end]
                if id(a) && d == "->" && id(b) && eq == "=" && id(v) && end == ";" =>
            {
                format!("{a}->{b}={v};")
            }
            _ => return Self::Unknown,
        };
        if piece.len() <= 128 {
            Self::Piece(piece.into())
        } else {
            Self::Unknown
        }
    }
}
