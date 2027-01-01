// Purpose: 헤더·위치·인자 문법에 근거해 외부 C/C++ 매크로의 구문 경계를 판정한다.
// Pattern: Structural Contract.
// Usage: 해석기가 가시성과 재정의를 확인한 뒤에만 계약을 적용한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/macros/expansion/models.rs, crates/kodstar-core/src/infrastructure/parse/cxx/preprocessor/tokens.rs.

use super::{args, identifier, lex};

#[derive(Default, Clone, Copy)]
pub(crate) struct Headers(u16);

const CATCH: u16 = 1;
const GTEST: u16 = 2;
const GMOCK: u16 = 128;
const FOUNDATION: u16 = 256;
const WINDOWS: u16 = 4;
const SSL: u16 = 8;
const GL: u16 = 16;
const EV: u16 = 32;
const QUEUE: u16 = 64;

impl Headers {
    pub(crate) fn observe(&mut self, name: &str) {
        self.0 |= match name {
            "catch.hpp" | "catch_amalgamated.hpp" => CATCH,
            s if s.starts_with("catch2/") => CATCH,
            "gtest.h" => GTEST,
            "gmock.h" => GTEST | GMOCK,
            s if s.starts_with("gmock/") => GTEST | GMOCK,
            "UIKit/UIKit.h"
            | "Foundation/Foundation.h"
            | "Foundation/NSObjCRuntime.h"
            | "Cocoa/Cocoa.h" => FOUNDATION,
            s if s.starts_with("gtest/") => GTEST,
            "windows.h" | "Windows.h" | "winsock2.h" | "winnt.h" | "winbase.h" | "winternl.h"
            | "sspi.h" | "security.h" | "ws2tcpip.h" => WINDOWS,
            s if s.starts_with("openssl/") || s.starts_with("wolfssl/") => SSL,
            s if s.starts_with("GL/")
                || s.starts_with("GLES")
                || s.starts_with("OpenGL/")
                || s.starts_with("glad") =>
            {
                GL
            }
            "ev.h" => EV,
            "sys/queue.h" => QUEUE,
            _ => 0,
        }
    }
}

/// This proves only the role of the invocation, never its replacement
/// text. A header name on its own cannot establish a concrete target.
pub(crate) struct Contract(u16);

impl Contract {
    pub(crate) fn supported(&self, headers: Headers) -> bool {
        headers.0 & self.0 != 0
    }

    pub(crate) fn declares_matcher(&self) -> bool {
        self.0 == GMOCK
    }
    pub(crate) fn is_queue(&self) -> bool {
        self.0 == QUEUE
    }

    pub(crate) fn provider(&self, path: &str) -> bool {
        let mut location = Headers::default();
        for (i, _) in path.match_indices('/') {
            location.observe(&path[i + 1..]);
        }
        location.observe(path);
        self.supported(location)
    }

    pub(crate) fn test_framework(headers: Headers) -> bool {
        headers.0 & CATCH != 0
    }
    pub(crate) fn guard(&self, condition: &str, name: &str) -> bool {
        if condition.contains("||") {
            return false;
        }
        condition.split(" && ").any(|term| {
            let term = term.trim_matches(['(', ')', ' ']);
            if let Some(symbol) = term.strip_prefix("defined(") {
                (self.0 == WINDOWS && matches!(symbol, "_WIN32" | "WIN32" | "_WIN64"))
                    || (self.0 == QUEUE && symbol == name)
            } else {
                false
            }
        })
    }

    pub(crate) fn recognize(name: &str, role: &str, source: &[u8]) -> Option<Self> {
        if role == "member-specifier" {
            return match name {
                "WINAPI" | "APIENTRY" | "CALLBACK" | "WINBASEAPI" | "NTAPI" | "WSAAPI"
                | "PASCAL" | "DECLSPEC_IMPORT" | "_CRTIMP" | "SECURITY_STATUS" | "NTSTATUS"
                | "BOOLEAN" | "UINT" | "ULONG" => Some(Self(WINDOWS)),
                "FOUNDATION_EXPORT" | "FOUNDATION_EXTERN" => Some(Self(FOUNDATION)),
                "GL_APIENTRYP" | "GLAPIENTRY" => Some(Self(GL)),
                "EV_P_" => Some(Self(EV)),
                _ => None,
            };
        }
        let invocation = lex(source, true)?;
        if invocation.first()? != name {
            return None;
        }
        let (fields, width) = args(&invocation[1..])?;
        if width + 1 != invocation.len() || fields.iter().any(Vec::is_empty) {
            return None;
        }
        let plain = fields.iter().all(|f| f.len() == 1 && identifier(&f[0]));
        let string = fields.iter().take(2).any(|arg| {
            arg.iter()
                .any(|w| w.starts_with('"') || w.starts_with("R\""))
        });
        match (name, role) {
            ("MOCK_METHOD", "fields")
                if (3..=4).contains(&fields.len())
                    && fields[1].len() == 1
                    && identifier(&fields[1][0])
                    && fields[2].first().is_some_and(|t| t == "(")
                    && fields[2].last().is_some_and(|t| t == ")")
                    && fields.get(3).is_none_or(|a| {
                        a.first().is_some_and(|t| t == "(") && a.last().is_some_and(|t| t == ")")
                    }) =>
            {
                Some(Self(GMOCK))
            }
            ("MATCHER", "function-block")
                if fields.len() == 2 && fields[0].len() == 1 && identifier(&fields[0][0]) =>
            {
                Some(Self(GMOCK))
            }
            ("GTEST_REMOVE_REFERENCE_AND_CONST_", "decorator" | "field-type")
                if fields.len() == 1 && plain =>
            {
                Some(Self(GTEST))
            }
            (_, "function-block") if google_test(name) && fields.len() == 2 && plain => {
                Some(Self(GTEST))
            }
            (_, "function-block" | "statement-block") if catch_test(name) && string => {
                Some(Self(CATCH))
            }
            (
                "SECTION" | "GIVEN" | "WHEN" | "THEN" | "AND_WHEN" | "AND_THEN" | "BENCHMARK",
                "statement-block" | "statement-call" | "terminated-block",
            ) if string => Some(Self(CATCH)),
            (
                "CHECKED_IF" | "CHECKED_ELSE" | "CATCH_CHECKED_IF" | "CATCH_CHECKED_ELSE",
                "statement-block",
            ) if !fields.is_empty() => Some(Self(CATCH)),
            ("CATCH_REGISTER_LISTENER", "outer") if fields.len() == 1 && plain => Some(Self(CATCH)),
            ("STACK_OF" | "WOLF_STACK_OF", "field-type") | ("DEFINE_STACK_OF", "outer")
                if fields.len() == 1 && plain =>
            {
                Some(Self(SSL))
            }
            ("LIST_ENTRY" | "TAILQ_ENTRY" | "STAILQ_ENTRY", "field-type")
                if fields.len() == 1 && plain =>
            {
                Some(Self(QUEUE))
            }
            ("LIST_HEAD" | "TAILQ_HEAD" | "STAILQ_HEAD", "field-type")
                if fields.len() == 2 && plain =>
            {
                Some(Self(QUEUE))
            }
            (
                "LIST_FOREACH" | "TAILQ_FOREACH" | "STAILQ_FOREACH",
                "statement-block" | "statement-call",
            ) if fields.len() == 3 => Some(Self(QUEUE)),
            _ => None,
        }
    }
}

impl super::Definition {
    pub(crate) fn declaration_modifier(&self) -> bool {
        if self.parameters.is_some() {
            return false;
        }
        let compact = self
            .body
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join(" ")
            .replace(" (", "(")
            .replace("( ", "(")
            .replace(" )", ")");
        super::super::macros::annotations::specifiers(&compact).is_some()
            || matches!(
                compact.as_str(),
                "WINAPI"
                    | "WINAPIV"
                    | "CDECL"
                    | "CALLBACK"
                    | "FAR CDECL"
                    | "NEAR CDECL"
                    | "__cdecl"
                    | "__stdcall"
            )
    }
    pub(crate) fn type_alias(&self) -> bool {
        self.parameters.is_none() && self.body.len() == 1 && identifier(&self.body[0])
    }

    pub(crate) fn queue_field(&self) -> bool {
        let w = &self.body;
        if !matches!(self.parameters.as_ref().map(Vec::len), Some(1 | 2))
            || w.first().is_none_or(|s| s != "struct")
            || w.last().is_none_or(|s| s != "}")
        {
            return false;
        }
        let Some(open) = w.iter().position(|s| s == "{") else {
            return false;
        };
        if !(1..=2).contains(&open) || open + 2 >= w.len() {
            return false;
        }
        let Some(body) =
            w[open + 1..w.len() - 1].strip_suffix(&[smol_str::SmolStr::new_static(";")])
        else {
            return false;
        };
        body.split(|w| w == ";").all(|field| match field {
            [a, b, p, c] => a == "struct" && identifier(b) && p == "*" && identifier(c),
            [a, b, p, q, c] => {
                a == "struct" && identifier(b) && p == "*" && q == "*" && identifier(c)
            }
            _ => false,
        })
    }

    pub(crate) fn registered_test(&self, source: &[u8]) -> bool {
        let Some(actual) = lex(source, true) else {
            return false;
        };
        let Some((actual, _)) = args(actual.get(1..).unwrap_or_default()) else {
            return false;
        };
        if self
            .parameters
            .as_ref()
            .is_none_or(|p| p.len() != actual.len())
            || !actual.iter().all(|f| f.len() == 1 && identifier(&f[0]))
        {
            return false;
        }
        let [label, rest @ ..] = self.body.as_slice() else {
            return false;
        };
        if label != "TEST_CASE" && label != "CATCH_TEST_CASE" {
            return false;
        }
        let Some((fields, size)) = args(rest) else {
            return false;
        };
        fields
            .first()
            .is_some_and(|arg| arg.iter().any(|t| t.starts_with('"')))
            && rest.get(size).is_some_and(|t| t == "{")
            && rest.last().is_some_and(|t| t == "}")
            && super::structure::interfaces(&self.body).is_some_and(|s| s.len() == size + 3)
    }

    pub(crate) fn transparent_statement(&self) -> bool {
        let Some([arg]) = self.parameters.as_deref() else {
            return false;
        };
        let mut body = self.body.clone();
        super::validation::strip_diagnostics(&mut body);
        body.as_slice() == std::slice::from_ref(arg)
    }
}

pub(crate) fn complete_statement(source: &[u8]) -> bool {
    let Some(tokens) = lex(source, true) else {
        return false;
    };
    let Some((fields, _)) = args(tokens.get(1..).unwrap_or_default()) else {
        return false;
    };
    let [words] = fields.as_slice() else {
        return false;
    };
    let mut stack = Vec::new();
    for t in words {
        match t.as_str() {
            "(" => stack.push(")"),
            "{" => stack.push("}"),
            "[" => stack.push("]"),
            ")" | "]" | "}" if stack.pop() != Some(t.as_str()) => return false,
            _ => {}
        }
    }
    stack.is_empty() && words.last().is_some_and(|w| w == ";")
}

pub(in crate::infrastructure::parse::cxx) fn google_test(name: &str) -> bool {
    matches!(
        name,
        "TEST" | "TEST_F" | "TEST_P" | "TYPED_TEST" | "TYPED_TEST_P"
    )
}

pub(in crate::infrastructure::parse::cxx) fn catch_test(name: &str) -> bool {
    matches!(
        name,
        "TEST_CASE"
            | "CATCH_TEST_CASE"
            | "SCENARIO"
            | "TEST_CASE_METHOD"
            | "TEMPLATE_TEST_CASE"
            | "TEMPLATE_LIST_TEST_CASE"
            | "TEMPLATE_PRODUCT_TEST_CASE"
            | "TEMPLATE_TEST_CASE_METHOD"
            | "TEMPLATE_LIST_TEST_CASE_METHOD"
            | "TEMPLATE_PRODUCT_TEST_CASE_METHOD"
            | "TEMPLATE_TEST_CASE_SIG"
            | "TEMPLATE_PRODUCT_TEST_CASE_SIG"
            | "TEMPLATE_TEST_CASE_METHOD_SIG"
            | "TEMPLATE_PRODUCT_TEST_CASE_METHOD_SIG"
    )
}
