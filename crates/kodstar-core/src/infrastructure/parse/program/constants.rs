// Purpose: Evaluate the flat constant lattice carried by reachable CFG edges.
// Pattern: IDE environment transformers.
// Usage: The value worklist updates assignments and selects feasible branch continuations.
// Related: crates/kodstar-core/src/infrastructure/parse/program/values.rs, crates/kodstar-core/src/infrastructure/parse/program/control.rs.

use super::{Node, text};
use crate::domain::program::predicate::{EQUAL, Guard};
use std::collections::BTreeMap;

/// An absent map entry is unknown. Unreachable is represented by no CFG input.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Constant {
    Bool(bool),
    Int(i64),
    Text(smol_str::SmolStr),
}

impl Constant {
    pub(super) fn guard(&self, slot: u32) -> Guard {
        let value = match self {
            Self::Bool(v) => vec![0, *v as u8],
            Self::Int(v) => {
                let mut key = vec![1];
                key.extend_from_slice(&((*v as u64) ^ (1 << 63)).to_be_bytes());
                key
            }
            Self::Text(v) => {
                let mut key = vec![2];
                key.extend_from_slice(blake3::hash(v.as_bytes()).as_bytes());
                key
            }
        };
        Guard {
            slot,
            mask: EQUAL,
            producer: None,
            value,
        }
    }
}

#[derive(Clone, Default, PartialEq)]
pub(super) struct Environment(BTreeMap<String, Constant>);

impl Environment {
    pub fn join(&mut self, other: &Self) -> bool {
        let old = self.0.len();
        self.0.retain(|key, v| other.0.get(key) == Some(v));
        old != self.0.len()
    }
    pub fn assign(&mut self, key: &str, value: Option<Constant>) {
        if let Some(value) = value {
            self.0.insert(key.to_owned(), value);
        } else {
            self.0.remove(key);
        }
    }
    pub fn evaluate(&self, n: Node<'_>, source: &[u8], depth: u8) -> Option<Constant> {
        if depth >= 24 || n.byte_range().len() > 512 {
            return None;
        }
        let read = |v| self.evaluate(v, source, depth + 1);
        let raw = text(n, source);
        match n.kind() {
            "parenthesized_expression"
            | "parenthesized"
            | "condition_clause"
            | "parentheses"
            | "condition" => read(n.named_child(0)?),
            "true" | "false" | "boolean" | "boolean_literal" | "bool_literal" | "bool"
            | "literal" | "boolean_value" => match raw {
                "true" | "True" => Some(Constant::Bool(true)),
                "false" | "False" => Some(Constant::Bool(false)),
                _ => None,
            },
            "string" | "string_literal" | "interpreted_string_literal" | "template_string" => {
                super::super::literals::string(n, source).map(|s| Constant::Text(s.into()))
            }
            "integer"
            | "number"
            | "integer_literal"
            | "decimal_integer_literal"
            | "int_literal"
            | "number_literal"
            | "integer_value" => raw.parse().ok().map(Constant::Int),
            "identifier" | "simple_identifier" | "var" | "variable_name" | "sym_lit" => {
                self.0.get(raw).cloned()
            }
            "unary_expression" | "not_operator" => {
                let arg = n.named_child(0)?;
                match (
                    source[n.start_byte()..arg.start_byte()].trim_ascii(),
                    read(arg)?,
                ) {
                    (b"!" | b"not", Constant::Bool(v)) => Some(Constant::Bool(!v)),
                    (b"-", Constant::Int(v)) => v.checked_neg().map(Constant::Int),
                    _ => None,
                }
            }
            "binary_expression"
            | "binary_operator"
            | "comparison_operator"
            | "comparison_expression"
            | "equality_expression"
            | "infix_expression" => {
                let a = n.child_by_field_name("left").or_else(|| n.named_child(0))?;
                let b = n
                    .child_by_field_name("right")
                    .or_else(|| n.named_child(n.named_child_count().checked_sub(1)? as u32))?;
                let op = source.get(a.end_byte()..b.start_byte())?.trim_ascii();
                let (u, v) = (read(a)?, read(b)?);
                Some(match (op, u, v) {
                    (b"+", Constant::Text(x), Constant::Text(y)) if x.len() + y.len() <= 4096 => {
                        Constant::Text(smol_str::format_smolstr!("{x}{y}"))
                    }
                    (b"==" | b"===", Constant::Text(x), Constant::Text(y)) => {
                        Constant::Bool(x == y)
                    }
                    (b"!=" | b"!==", Constant::Text(x), Constant::Text(y)) => {
                        Constant::Bool(x != y)
                    }
                    (b"+", Constant::Int(x), Constant::Int(y)) => Constant::Int(x.checked_add(y)?),
                    (b"-", Constant::Int(x), Constant::Int(y)) => Constant::Int(x.checked_sub(y)?),
                    (b"*", Constant::Int(x), Constant::Int(y)) => Constant::Int(x.checked_mul(y)?),
                    (b"&", Constant::Int(x), Constant::Int(y)) => Constant::Int(x & y),
                    (b"|", Constant::Int(x), Constant::Int(y)) => Constant::Int(x | y),
                    (b"^", Constant::Int(x), Constant::Int(y)) => Constant::Int(x ^ y),
                    (b"==" | b"===", Constant::Int(x), Constant::Int(y)) => Constant::Bool(x == y),
                    (b"!=" | b"!==", Constant::Int(x), Constant::Int(y)) => Constant::Bool(x != y),
                    (b"==" | b"===", Constant::Bool(x), Constant::Bool(y)) => {
                        Constant::Bool(x == y)
                    }
                    (b"!=" | b"!==", Constant::Bool(x), Constant::Bool(y)) => {
                        Constant::Bool(x != y)
                    }
                    (b"&&" | b"and", Constant::Bool(x), Constant::Bool(y)) => {
                        Constant::Bool(x && y)
                    }
                    (b"||" | b"or", Constant::Bool(x), Constant::Bool(y)) => Constant::Bool(x || y),
                    (b"<", Constant::Int(x), Constant::Int(y)) => Constant::Bool(x < y),
                    (b">", Constant::Int(x), Constant::Int(y)) => Constant::Bool(x > y),
                    (b"<=", Constant::Int(x), Constant::Int(y)) => Constant::Bool(x <= y),
                    (b">=", Constant::Int(x), Constant::Int(y)) => Constant::Bool(x >= y),
                    _ => return None,
                })
            }
            _ => None,
        }
    }
}
