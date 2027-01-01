// Purpose: 검증된 매크로의 인자에서 등록 대상, 타입 의존성, 분기와 호출 효과를 추출한다.
// Pattern: Semantic Projection.
// Usage: 이름 재정의·가시성·선언 형식이 확인된 지점만 해석한다.
// Related: crates/kodstar-core/src/infrastructure/parse/cxx/preprocessor/contracts.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/macros/expansion.rs.

use super::{
    args,
    contracts::{catch_test, google_test},
    identifier, lex,
};
use crate::domain::results::MacroEffect;
use smol_str::SmolStr;

// Scope operators and template suffixes can hide other declarations.
// Never use a lone component of a qualified type as a graph endpoint.
fn plain(tokens: &[SmolStr]) -> Option<String> {
    let [v] = tokens else { return None };
    (identifier(v) && v.len() <= 256).then(|| v.to_string())
}

pub(crate) fn interpret(
    name: &str,
    role: &str,
    source: &[u8],
    closing: bool,
) -> Option<MacroEffect> {
    use MacroEffect::*;
    if role == "block-control" {
        return Some(ExceptionRegion);
    }
    if role == "member-specifier" {
        return Some(match name {
            "SECURITY_STATUS" | "NTSTATUS" | "BOOLEAN" | "UINT" | "ULONG" => {
                PlatformType { name: name.into() }
            }
            "WINBASEAPI" | "DECLSPEC_IMPORT" | "_CRTIMP" | "FOUNDATION_EXPORT"
            | "FOUNDATION_EXTERN" => ImportDeclaration,
            "EV_P_" => LoopParameter,
            _ => CallingConvention {
                api: name.into(),
                pointer: name == "GL_APIENTRYP"
                    || source[name.len()..].trim_ascii_start().starts_with(b"*"),
            },
        });
    }
    let invocation = lex(source, true)?;
    let (fields, _) = args(invocation.get(1..)?)?;
    let first = fields.first()?;
    Some(match (name, role) {
        ("MOCK_METHOD", "fields") => MockMethod {
            name: plain(fields.get(1)?)?,
        },
        ("MATCHER", "function-block") => Matcher {
            name: plain(first)?,
        },
        ("GTEST_REMOVE_REFERENCE_AND_CONST_", _) => StripReferenceAndConst {
            operand: plain(first)?,
        },
        (_, "function-block") if google_test(name) => RegisterTest {
            framework: "gtest".into(),
            suite: plain(first),
            fixture: (name != "TEST").then(|| plain(first)).flatten(),
            variant: None,
            type_arguments: None,
        },
        (_, "function-block" | "statement-block") if catch_test(name) => {
            let method = name.contains("METHOD");
            let template = name.contains("TEMPLATE");
            let header = 2 + usize::from(method) + usize::from(name.ends_with("_SIG"));
            RegisterTest {
                framework: "catch2".into(),
                suite: None,
                fixture: if method { plain(first) } else { None },
                variant: None,
                type_arguments: template.then(|| fields.len().saturating_sub(header)),
            }
        }
        ("CATCH_REGISTER_LISTENER", _) => RegisterListener {
            listener: plain(first)?,
        },
        ("SECTION" | "GIVEN" | "WHEN" | "THEN" | "AND_WHEN" | "AND_THEN", _) => TestSection {
            role: name.to_ascii_lowercase(),
        },
        ("CHECKED_IF" | "CHECKED_ELSE" | "CATCH_CHECKED_IF" | "CATCH_CHECKED_ELSE", _) => {
            CheckedBranch {
                when_true: name.ends_with("_IF"),
            }
        }
        ("BENCHMARK", _) => Benchmark,
        ("STACK_OF" | "WOLF_STACK_OF" | "DEFINE_STACK_OF", _) => StackType {
            element: plain(first)?,
            declares: name == "DEFINE_STACK_OF",
        },
        ("LIST_ENTRY" | "TAILQ_ENTRY" | "STAILQ_ENTRY", _) => QueueEntry {
            element: plain(first)?,
        },
        ("LIST_HEAD" | "TAILQ_HEAD" | "STAILQ_HEAD", _) => QueueHead {
            name: plain(first)?,
            element: plain(fields.get(1)?)?,
        },
        ("LIST_FOREACH" | "TAILQ_FOREACH" | "STAILQ_FOREACH", _) => QueueIteration {
            link: plain(fields.get(2)?)?,
        },
        (_, "outer") => RegisterTest {
            framework: "catch2".into(),
            suite: None,
            fixture: None,
            variant: plain(first),
            type_arguments: None,
        },
        _ => {
            let call = first
                .windows(2)
                .find(|w| {
                    w[1] == "("
                        && identifier(&w[0])
                        && !super::super::tokens::control_keyword(w[0].as_bytes())
                        && w[0].len() <= 256
                })
                .map(|w| w[0].to_string());
            if closing {
                ExceptionHandler { call }
            } else {
                ForwardStatement { call }
            }
        }
    })
}
