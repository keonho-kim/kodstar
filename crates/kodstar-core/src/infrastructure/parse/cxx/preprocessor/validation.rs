// Purpose: 각 전개 대안이 실제 사용 지점에서 선언 또는 블록 경계를 보존하는지 검증한다.
// Pattern: Structural Verification.
// Usage: 이름 해석기가 단일 세대 안에서 파서와 검증된 토큰 구조를 재사용한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/preprocessor/mod.rs, crates/kodstar-core/src/infrastructure/parse/cxx/macros/annotations.rs.

use super::super::macros::annotations::specifiers;
use super::{Environment, Expansion, Words, args, lex};
use crate::{
    Cancellation,
    domain::{diagnostics::Result, languages::Language},
    infrastructure::parse::ParseSession,
};
use std::{collections::BTreeMap, path::Path};

#[derive(Clone, Eq, PartialEq)]
pub(crate) enum Shape {
    Complete,
    ArrayStart,
    ArrayItem,
    ArrayEnd,
    Open { names: Vec<String>, depth: usize },
    Close(usize),
}

impl Shape {
    // Store only digests of qualified spelling. All inline tails are also
    // reachable from the enclosing namespace, even without spelling the tail.
    fn boundary(words: &Words) -> Option<Self> {
        if words.is_empty() {
            return None;
        }
        if words.iter().all(|s| s == "}") {
            return Some(Self::Close(words.len()));
        }
        let mut names = Vec::new();
        let mut path = String::new();
        let mut rest = words.as_slice();
        let mut depth = 0;
        while !rest.is_empty() {
            let inline = rest.first()?.as_str() == "inline";
            if inline {
                rest = &rest[1..]
            }
            let [kind, name, brace, tail @ ..] = rest else {
                return None;
            };
            if kind != "namespace"
                || brace != "{"
                || !super::identifier(name)
                || name.len() > 256
                || depth == 8
            {
                return None;
            }
            if !inline {
                names.clear()
            }
            if !path.is_empty() {
                path.push_str("::")
            }
            path.push_str(name);
            names.push(blake3::hash(path.as_bytes()).to_hex().to_string());
            depth += 1;
            rest = tail;
        }
        Some(Self::Open { names, depth })
    }
}

pub(crate) struct Verifier {
    parser: ParseSession,
    checked: BTreeMap<[u8; 32], bool>,
}

impl Verifier {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            parser: ParseSession::new(limit),
            checked: BTreeMap::new(),
        }
    }

    pub(crate) fn verify(
        &mut self,
        language: Language,
        role: &str,
        source: &[u8],
        name: &str,
        env: &mut impl Environment,
        cancel: &Cancellation,
    ) -> Result<Option<Shape>> {
        let Some(invocation) = lex(source, true) else {
            return Ok(None);
        };
        if invocation.first().is_none_or(|n| n != name) {
            return Ok(None);
        }
        // A trailing semicolon belongs to the caller, not the replacement.
        // Only use punctuation actually present at this invocation.
        let following = if matches!(
            role,
            "outer" | "statement-call" | "switch-items" | "fields" | "prototype-wrapper"
        ) {
            let sample = &source[..source.len().min(super::MAX_BYTES)];
            super::super::tokens::call_end(sample, name.len(), cancel)?
                .and_then(|end| sample[end..].trim_ascii_start().first())
                .copied()
        } else {
            None
        };
        let terminated = following == Some(b';');
        let role = if role == "prototype-wrapper" && following == Some(b'{') {
            "function-block"
        } else {
            role
        };
        let mut expansion = Expansion {
            env,
            cancel,
            stack: Vec::new(),
            selectors: Vec::new(),
            remaining: 16384,
        };
        let Some(options) = expansion.expand(&invocation)? else {
            return Ok(None);
        };
        let mut result = None;
        // A conditional statement wrapper may deliberately disappear.
        // Require a statement in at least one alternative, never a bare type.
        let optional_statement = role == "field-type"
            && options.iter().any(|v| !v.words.is_empty())
            && options.iter().all(|v| {
                v.words.is_empty()
                    || v.words.last().is_some_and(|w| w == ";")
                    || v.words.first().is_some_and(|w| w == "if")
                        && v.words.last().is_some_and(|w| w == "}")
            });
        let role = if optional_statement {
            "statement-call"
        } else {
            role
        };
        let multiple = options.len() > 1;
        for variant in options {
            let mut tokens = variant.words;
            if language == Language::C && matches!(role, "outer" | "decorator" | "member-specifier")
            {
                super::structure::normalize_attributes(&mut tokens);
            }
            if role == "enum-items" {
                super::structure::enum_attribute(&mut tokens);
            }
            if tokens == invocation {
                return Ok(None);
            }
            let shape = if super::structure::modifier(name, &tokens, role, multiple) {
                Shape::Complete
            } else if language == Language::C
                && tokens.len() >= 2
                && tokens[tokens.len() - 2] == "="
                && tokens[tokens.len() - 1] == "{"
                && tokens.iter().any(|word| word == "[")
                && self.accepts(language, "array-start", &tokens, cancel)?
            {
                Shape::ArrayStart
            } else if language == Language::C
                && tokens.first().is_some_and(|t| t == "{")
                && tokens.last().is_some_and(|t| t == ",")
                && self.accepts(language, "array-item", &tokens, cancel)?
            {
                Shape::ArrayItem
            } else if language == Language::C
                && tokens.len() >= 2
                && tokens[tokens.len() - 2] == "}"
                && tokens[tokens.len() - 1] == ";"
                && self.accepts(language, "array-end", &tokens, cancel)?
            {
                Shape::ArrayEnd
            } else if language == Language::Cpp
                && role == "outer"
                && let Some(boundary) = Shape::boundary(&tokens)
            {
                boundary
            } else {
                let mut tokens = tokens;
                if terminated
                    && !tokens.is_empty()
                    && tokens.last().is_some_and(|t| t != ";")
                    && !(role == "prototype-wrapper" && tokens[0] == "(")
                {
                    tokens.push(";".into());
                }
                if !self.accepts(language, role, &tokens, cancel)? {
                    // A caller may provide a declaration list where the grammar
                    // initially saw a qualifier. Check the exposed signatures.
                    if language != Language::C
                        || !matches!(role, "outer" | "decorator" | "member-specifier")
                    {
                        return Ok(None);
                    }
                    let Some(surface) = super::structure::interfaces(&tokens) else {
                        return Ok(None);
                    };
                    if !self.accepts(language, "function-list", &surface, cancel)? {
                        return Ok(None);
                    }
                }
                Shape::Complete
            };
            if result.as_ref().is_some_and(|previous| *previous != shape) {
                return Ok(None);
            }
            result = Some(shape);
        }
        Ok(result)
    }

    fn accepts(
        &mut self,
        language: Language,
        role: &str,
        words: &Words,
        cancel: &Cancellation,
    ) -> Result<bool> {
        if words.is_empty() {
            return Ok(!matches!(
                role,
                "function-block"
                    | "literal-type"
                    | "unnamed-constraint"
                    | "field-type"
                    | "prototype-wrapper"
                    | "array-value"
            ));
        }
        // Tree-sitter lexes [[ and ]] as tokens in attribute positions.
        // Keep the contents of string and character literals intact.
        let mut flat = String::new();
        for (i, word) in words.iter().enumerate() {
            if i > 0 && !(matches!(word.as_str(), "[" | "]") && words[i - 1] == *word) {
                flat.push(' ')
            }
            flat.push_str(word);
        }
        if matches!(
            role,
            "member-specifier" | "bare-token" | "outer" | "format-attribute" | "decorator"
        ) {
            let compact = flat
                .replace(" (", "(")
                .replace("( ", "(")
                .replace(" )", ")")
                .replace(" :: ", "::")
                .replace("[[ ", "[[")
                .replace(" ]]", "]]");
            if specifiers(&compact).is_some() {
                return Ok(true);
            }
            if let [left, second, attr, open, message, close, right, last] = words.as_slice()
                && left == "["
                && second == "["
                && matches!(attr.as_str(), "deprecated" | "nodiscard")
                && open == "("
                && message.starts_with('"')
                && close == ")"
                && right == "]"
                && last == "]"
            {
                return Ok(true);
            }
            if words[0] == "__attribute__" || words[0] == "__declspec" || words[0] == "alignas" {
                return Ok(args(&words[1..]).is_some_and(|(_, n)| n + 1 == words.len())
                    && !flat.contains(['{', '}', ';', '#']));
            }
        }
        if matches!(role, "statement-block" | "block-control")
            && !matches!(
                words[0].as_str(),
                "if" | "for" | "while" | "switch" | "do" | "else" | "try" | "catch"
            )
        {
            return Ok(false);
        }
        let code = match role {
            "enum-items" if !flat.contains([';', '{', '}']) => format!("enum probe {{ {flat} }};"),
            "fields" => format!("struct probe {{ {flat} }};"),
            "switch-items" => format!("void probe() {{ switch(0) {{ {flat} }} }}"),
            "array-value" if words[0] == "{" && words.last().is_some_and(|s| s == "}") => {
                format!("int probe[] = {flat};")
            }
            "array-start" => format!("{flat} 0 }};"),
            "array-item" => format!("int values[] = {{ {flat} }};"),
            "array-end" => format!("int values[] = {{ {flat}"),
            "group-open" if words.last().is_some_and(|s| s == "{") => {
                format!("void probe() {{ {flat} }} }}")
            }
            "function-block" => format!("{flat} {{}}"),
            "terminated-block" => format!("void probe() {{ {flat} {{}}; }}"),
            "field-type" if matches!(words[0].as_str(), "struct" | "union" | "enum") => {
                format!("struct holder {{ {flat} member; }};")
            }
            "field-type"
                if language == Language::Cpp
                    && flat.contains("::")
                    && !flat.contains([';', '{', '}']) =>
            {
                format!("using probe = typename {flat};")
            }
            "prototype-wrapper" if words[0] == "(" => format!("void probe{flat};"),
            "prototype-wrapper" if flat.ends_with(';') && !flat.contains(['{', '}']) => flat,
            "statement-call" if words[0] == "namespace" => flat,
            "statement-block" | "block-control"
                if words[0] == "try" && language == Language::Cpp =>
            {
                format!("void probe(){{ {flat} {{}} catch (...) {{}} }}")
            }
            "statement-block" | "block-control"
                if words[0] == "catch" && language == Language::Cpp =>
            {
                format!("void probe(){{ try {{}} {flat} {{}} }}")
            }
            "statement-block" | "block-control" => format!("void probe() {{ {flat} {{}} }}"),
            "outer" | "function-list" => flat,
            "member-specifier" if words[0] == "typedef" && flat.ends_with(';') => flat,
            "decorator" | "field-type"
                if flat.ends_with(';') || words[0] == "if" && flat.ends_with('}') =>
            {
                format!("void probe() {{ {flat} }}")
            }
            "statement-call" | "bare-token" => format!("void probe() {{ {flat} }}"),
            _ => return Ok(false),
        };
        let mut digest = blake3::Hasher::new();
        digest.update(language.as_str().as_bytes());
        digest.update(role.as_bytes());
        digest.update(code.as_bytes());
        let key = *digest.finalize().as_bytes();
        if let Some(found) = self.checked.get(&key) {
            return Ok(*found);
        }
        let path = Path::new(if language == Language::Cpp {
            "macro.cpp"
        } else {
            "macro.c"
        });
        let grammar = crate::infrastructure::languages::grammar(language, path)?;
        let tree = self
            .parser
            .parse_candidate(&grammar, path, code.as_bytes(), cancel)?;
        let root = tree.root_node();
        let mut valid = !root.has_error() && root.named_child_count() > 0;
        // A second structural macro or a recovered token inside the surrogate
        // would move the original uncertainty rather than discharge it.
        if valid {
            let mut cursor = tree.walk();
            'walk: loop {
                let node = cursor.node();
                if node.kind().starts_with("macro_") || node.grammar_name() == "modifier_identifier"
                {
                    valid = false;
                    break;
                }
                if cursor.goto_first_child() {
                    continue;
                }
                while !cursor.goto_next_sibling() {
                    if !cursor.goto_parent() {
                        break 'walk;
                    }
                }
            }
            if role == "function-list" {
                let mut children = root.walk();
                valid &= root.named_children(&mut children).all(|n| {
                    matches!(
                        n.kind(),
                        "function_definition"
                            | "declaration"
                            | "type_definition"
                            | "struct_specifier"
                            | "enum_specifier"
                            | "union_specifier"
                    )
                });
            }
            if role == "prototype-wrapper" {
                valid &= root.named_child_count() == 1
                    && root
                        .named_child(0)
                        .is_some_and(|n| n.kind() == "declaration");
            }
            if role == "function-block" {
                valid &= root
                    .named_child((root.named_child_count() - 1) as u32)
                    .is_some_and(|n| n.kind() == "function_definition");
            }
        }
        if self.checked.len() < 2048 {
            self.checked.insert(key, valid);
        }
        Ok(valid)
    }
}

// Warning controls do not contribute a binding. Preserve every other
// pragma, including push_macro/pop_macro, as an unverified operation.
pub(super) fn strip_diagnostics(words: &mut Words) {
    let mut at = 0;
    while at < words.len() {
        let kind = words[at].as_str();
        if matches!(kind, "_Pragma" | "__pragma")
            && let Some((fields, width)) = args(&words[at + 1..])
            && let Some(first) = fields.first().and_then(|f| f.first())
            && ((kind == "__pragma" && first == "warning")
                || (kind == "_Pragma"
                    && fields.len() == 1
                    && fields[0].len() == 1
                    && [
                        "\"GCC diagnostic ",
                        "\"clang diagnostic ",
                        "\"warning(",
                        "\"diag ",
                        "\"diag_suppress ",
                        "\"diag_suppress=",
                        "\"diag_default=",
                        "\"GCC optimize(",
                        "\"GCC optimize (",
                        "\"GCC push_options\"",
                        "\"GCC pop_options\"",
                        "\"nv_diagnostic ",
                        "\"nv_diag_suppress ",
                    ]
                    .iter()
                    .any(|prefix| first.starts_with(prefix))))
        {
            words.drain(at..=at + width);
        } else {
            at += 1
        }
    }
}
