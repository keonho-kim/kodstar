// Purpose: 전개된 선언의 괄호 균형과 본문 바깥의 토큰만 추출해 경계 검증에 사용한다.
// Pattern: Pushdown Automaton.
// Usage: 큰 C 선언 묶음과 속성, 전처리기 인자를 사용 문법에 맞춰 검증한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/preprocessor/validation.rs, crates/kodstar-core/src/infrastructure/parse/cxx/preprocessor/tokens.rs.

use super::{Words, args, identifier};
use smol_str::SmolStr;

// Distinguish generated function bodies from struct bodies, array values,
// nested lambdas and arguments. Never accept a crossed or missing closer.
pub(super) fn interfaces(words: &Words) -> Option<Words> {
    let mut stack = Vec::new();
    let mut start = 0;
    let mut inside = false;
    let mut result = Words::new();
    for (i, t) in words.iter().enumerate() {
        let close = match t.as_str() {
            "(" => ")",
            "[" => "]",
            "{" => {
                if stack.is_empty() && i > 0 && words[i - 1] == ")" {
                    result.extend_from_slice(&words[start..=i]);
                    inside = true;
                }
                "}"
            }
            ")" | "]" | "}" => {
                if stack.pop() != Some(t.as_str()) {
                    return None;
                }
                if inside && stack.is_empty() {
                    inside = false;
                    start = i;
                }
                continue;
            }
            // Token pasting and stringification cannot introduce braces
            // when the operands are identifiers. Reject malformed operators.
            "#" if words.get(i + 1).is_some_and(|v| identifier(v)) => continue,
            "##" if i > 0
                && identifier(&words[i - 1])
                && words.get(i + 1).is_some_and(|v| identifier(v)) =>
            {
                continue;
            }
            "#" | "##" => return None,
            _ => continue,
        };
        if stack.len() >= 128 {
            return None;
        }
        stack.push(close);
    }
    if start == 0 || !stack.is_empty() {
        return None;
    }
    result.extend_from_slice(&words[start..]);
    Some(result)
}

// GCC and MSVC allow a deprecated attribute in the middle of an
// enumerator. Only discard a well-formed attribute, never its initializer.
pub(super) fn enum_attribute(words: &mut Words) {
    if words.len() < 6 || !identifier(&words[0]) || words[1] != "__attribute__" {
        return;
    }
    let Some((fields, n)) = args(&words[2..]) else {
        return;
    };
    let [arg] = fields.as_slice() else { return };
    let [open, attr, begin, literals @ .., end, close] = arg.as_slice() else {
        return;
    };
    if open == "("
        && attr == "deprecated"
        && begin == "("
        && end == ")"
        && close == ")"
        && !literals.is_empty()
        && literals
            .iter()
            .all(|t| t.starts_with('"') && t.ends_with('"'))
    {
        words.drain(1..2 + n);
    }
}

pub(super) fn modifier(name: &str, tokens: &[SmolStr], role: &str, multiple: bool) -> bool {
    if !matches!(role, "member-specifier" | "array-value" | "decorator") {
        return false;
    }
    match tokens {
        [memory, abi]
            if multiple
                && role == "member-specifier"
                && matches!(memory.as_str(), "FAR" | "NEAR")
                && matches!(abi.as_str(), "CDECL" | "PASCAL" | "WINAPI") =>
        {
            true
        }
        [s] if s == "_NOEXCEPT" || s == "noexcept" => true,
        [s] if role == "member-specifier"
            && matches!(
                s.as_str(),
                "near"
                    | "_near"
                    | "__near"
                    | "far"
                    | "_far"
                    | "__far"
                    | "__cdecl"
                    | "__stdcall"
                    | "_cdecl"
                    | "_stdcall"
                    | "__fastcall"
            ) =>
        {
            true
        }
        [s] if multiple
            && role == "member-specifier"
            && matches!(s.as_str(), "WINAPI" | "WINAPIV" | "CDECL" | "CALLBACK") =>
        {
            true
        }
        [comma, ty] if role == "member-specifier" && multiple && comma == "," && identifier(ty) => {
            true
        }
        // Some platforms typedef the result while other branches spell
        // out the underlying integer type. Neither declares another scope.
        [s] if multiple && matches!(s.as_str(), "DWORD" | "ULONG" | "BOOL" | "UINT") => true,
        [sign, ty]
            if multiple
                && matches!(sign.as_str(), "unsigned" | "signed")
                && matches!(ty.as_str(), "int" | "long" | "short" | "char") =>
        {
            true
        }
        [s] if multiple && name.ends_with("_EXTERN") && s.strip_suffix("_SYMBOL") == Some(name) => {
            true
        }
        _ => false,
    }
}

// An attribute can obscure a generated prototype even though it cannot
// introduce another scope. Preserve every unknown attribute.
pub(super) fn normalize_attributes(words: &mut Words) {
    let mut i = 0;
    while i < words.len() {
        match words[i].as_str() {
            "__global" if i == 0 || words[i - 1] == ";" => {
                words.remove(i);
                continue;
            }
            "__attribute__" | "__declspec" => {
                if let Some((_, n)) = args(&words[i + 1..]) {
                    let spelling = words[i..=i + n].join("");
                    if super::super::macros::annotations::specifiers(&spelling).is_some() {
                        words.drain(i..=i + n);
                        continue;
                    }
                }
            }
            s if (s.ends_with("__inline") || s.ends_with("_INLINE"))
                && i > 0
                && words[i - 1] == "static" =>
            {
                words[i] = "inline".into();
            }
            _ => {}
        }
        i += 1;
    }
}
