// Purpose: MCP 필드의 JSON Schema와 공개 가능한 값 검증 오류를 같은 타입에서 만든다.
// Pattern: Value Objects.
// Usage: 도구 목록 생성과 요청 파싱에서 허용된 필드에만 사용한다.
// Related: crates/kodstar-cli/src/mcp/schema/fields.rs, crates/kodstar-core/src/domain/relations.rs.

use kodstar_core::RelationKind;
use serde_json::{Value, json};

pub(super) enum Kind {
    Text,
    Confirmation,
    Flag,
    Choice(&'static [&'static str]),
    Number(u64, u64),
    Position,
    Relations,
}

pub(super) struct Field {
    pub actions: &'static [&'static str],
    pub name: &'static str,
    pub kind: Kind,
    pub description: &'static str,
}

impl Field {
    pub(super) fn new(
        name: &'static str,
        kind: Kind,
        actions: &'static [&'static str],
        description: &'static str,
    ) -> Self {
        Self {
            name,
            kind,
            actions,
            description,
        }
    }
    pub fn schema(&self) -> Value {
        let mut schema = match self.kind {
            Kind::Confirmation => json!({"enum":[true,"remove_kodstar"]}),
            Kind::Text => json!({"type":"string","minLength":1}),
            Kind::Flag => json!({"type":"boolean"}),
            Kind::Choice(values) => json!({"type":"string","enum":values}),
            Kind::Number(min, max) => {
                let mut n = json!({"type":"integer","minimum":min});
                if max < u64::MAX {
                    n["maximum"] = json!(max);
                }
                n
            }
            Kind::Position => json!({"type":"array","minItems":2,"maxItems":2,
                "items":{"type":"integer","minimum":1}}),
            Kind::Relations => json!({"type":"array",
                "items":{"type":"string","enum":RelationKind::ALL.map(|r| r.as_str())}}),
        };
        match self.name {
            "limit" => schema["default"] = json!(crate::agent::DEFAULT_ROWS),
            "refresh" => schema["default"] = json!("metadata"),
            "evidence" => schema["default"] = json!("standard"),
            _ => {}
        }
        schema["description"] = self.description.into();
        schema
    }

    pub fn validate(&self, value: &Value) -> Result<(), String> {
        let expected = match self.kind {
            Kind::Confirmation if value == true || value == "remove_kodstar" => return Ok(()),
            Kind::Confirmation => "true or remove_kodstar",
            Kind::Text
                if value
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty() && !s.contains('\0')) =>
            {
                return Ok(());
            }
            Kind::Text => "a nonempty string without NUL",
            Kind::Flag if value.is_boolean() => return Ok(()),
            Kind::Flag => "a boolean",
            Kind::Choice(items) if value.as_str().is_some_and(|s| items.contains(&s)) => {
                return Ok(());
            }
            Kind::Choice(items) => {
                return Err(format!("Choose {} from [{}].", self.name, items.join(", ")));
            }
            Kind::Number(min, max) => {
                if value.as_u64().is_some_and(|n| (min..=max).contains(&n)) {
                    return Ok(());
                }
                let range = if max == u64::MAX {
                    format!("at least {min}")
                } else {
                    format!("from {min} to {max}")
                };
                return Err(format!("{} must be an integer {range}.", self.name));
            }
            Kind::Position
                if value.as_array().is_some_and(|v| {
                    v.len() == 2 && v.iter().all(|x| x.as_u64().is_some_and(|n| n > 0))
                }) =>
            {
                return Ok(());
            }
            Kind::Position => "[line, UTF-8 byte column], both starting at 1",
            Kind::Relations
                if value.as_array().is_some_and(|v| {
                    v.iter().all(|x| {
                        x.as_str()
                            .is_some_and(|s| RelationKind::ALL.iter().any(|r| r.as_str() == s))
                    })
                }) =>
            {
                return Ok(());
            }
            Kind::Relations => "an array of relation names from tools/list, such as [\"calls\"]",
        };
        Err(format!("{} must be {expected}.", self.name))
    }
}
