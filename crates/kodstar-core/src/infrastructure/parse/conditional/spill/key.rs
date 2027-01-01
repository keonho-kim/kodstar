// Purpose: 조건부 병합 키를 원문 복사 없이 Protobuf 필드로 기록한다.
// Pattern: Streaming Encoder.
// Usage: spill의 해시·청크 쓰기·충돌 대조가 같은 순서로 키를 직렬화한다.
// Related: crates/kodstar-core/src/domain/facts.rs, crates/kodstar-core/src/infrastructure/parse/conditional/spill/stream.rs.

use crate::domain::{
    facts::{Definition, Fact, Scope},
    source::SourceSpan,
};
use prost::encoding::{WireType, encode_key, encode_varint};
use std::io::{self, Write};

// These keys only live for one merge. Keep the three ID spaces separate.
// Explicit zero and empty fields must remain distinct from absent optional fields.
pub(in crate::infrastructure::parse::conditional) trait Key {
    const KIND: u8;
    fn write_key(&self, output: &mut impl Write) -> io::Result<()>;
}

struct Fields<'a, W>(&'a mut W);

impl<W: Write> Fields<'_, W> {
    fn header(&mut self, tag: u32, wire: WireType, value: u64) -> io::Result<()> {
        // Up to five bytes for a field key and ten for a u64 or length.
        let mut bytes = [0u8; 15];
        let mut tail = &mut bytes[..];
        encode_key(tag, wire, &mut tail);
        encode_varint(value, &mut tail);
        let used = 15 - tail.len();
        self.0.write_all(&bytes[..used])
    }
    fn number(&mut self, tag: u32, value: impl Into<u64>) -> io::Result<()> {
        self.header(tag, WireType::Varint, value.into())
    }
    fn text(&mut self, tag: u32, value: &str) -> io::Result<()> {
        self.header(tag, WireType::LengthDelimited, value.len() as u64)?;
        self.0.write_all(value.as_bytes())
    }
    fn span(&mut self, start: u32, span: SourceSpan) -> io::Result<()> {
        let SourceSpan {
            start_byte,
            end_byte,
            line,
            column,
            end_line,
            end_column,
        } = span;
        for (offset, value) in [start_byte, end_byte, line, column, end_line, end_column]
            .into_iter()
            .enumerate()
        {
            self.number(start + offset as u32, value as u64)?;
        }
        Ok(())
    }
    fn scope(&mut self, scope: &Scope) -> io::Result<()> {
        let Scope {
            local_id,
            parent,
            span,
        } = scope;
        self.number(17, *local_id)?;
        if let Some(parent) = parent {
            self.number(18, *parent)?;
        }
        self.span(19, *span)
    }
    fn definition(&mut self, definition: &Definition) -> io::Result<()> {
        let Definition {
            local_id,
            owner,
            scope,
            name,
            qualified_name,
            kind,
            signature,
            condition,
            span,
            exported,
        } = definition;
        self.number(2, *local_id)?;
        if let Some(owner) = owner {
            self.number(3, *owner)?;
        }
        self.number(4, *scope)?;
        self.text(5, name)?;
        self.text(6, qualified_name)?;
        self.text(7, kind.as_str())?;
        self.text(8, signature)?;
        if let Some(condition) = condition {
            self.text(9, condition)?;
        }
        self.number(10, *exported)?;
        self.span(11, *span)
    }
}

impl Key for (Definition, Option<Scope>) {
    const KIND: u8 = 0;
    fn write_key(&self, output: &mut impl Write) -> io::Result<()> {
        let mut fields = Fields(output);
        fields.definition(&self.0)?;
        if let Some(scope) = &self.1 {
            fields.scope(scope)?;
        }
        Ok(())
    }
}

impl Key for Scope {
    const KIND: u8 = 1;
    fn write_key(&self, output: &mut impl Write) -> io::Result<()> {
        Fields(output).scope(self)
    }
}

impl Key for Fact {
    const KIND: u8 = 2;
    fn write_key(&self, output: &mut impl Write) -> io::Result<()> {
        let mut f = Fields(output);
        match self {
            Fact::Definition(value) => {
                f.number(1, 1u8)?;
                f.definition(value)
            }
            Fact::Scope(value) => {
                f.number(1, 2u8)?;
                f.scope(value)
            }
            Fact::Binding(value) => {
                let crate::domain::facts::Binding {
                    scope,
                    name,
                    target,
                    module,
                    imported_name,
                    type_name,
                    kind,
                    span,
                } = value;
                f.number(1, 3u8)?;
                f.number(2, *scope)?;
                f.text(3, name)?;
                if let Some(id) = target {
                    f.number(4, *id)?;
                }
                if let Some(s) = module {
                    f.text(5, s)?;
                }
                if let Some(s) = imported_name {
                    f.text(6, s)?;
                }
                if let Some(s) = type_name {
                    f.text(7, s)?;
                }
                f.text(8, kind)?;
                f.span(11, *span)
            }
            Fact::Use(value) => {
                let crate::domain::facts::SyntaxUse {
                    source,
                    scope,
                    expression,
                    relation,
                    span,
                    condition,
                    type_only,
                } = value;
                f.number(1, 4u8)?;
                f.number(2, *source)?;
                f.number(3, *scope)?;
                f.text(4, expression)?;
                f.text(5, relation.as_str())?;
                if let Some(s) = condition {
                    f.text(6, s)?;
                }
                f.number(7, *type_only)?;
                f.span(11, *span)
            }
            Fact::Program { owner, body, span } => {
                f.number(1, 6u8)?;
                f.number(2, *owner)?;
                f.header(3, WireType::LengthDelimited, body.len() as u64)?;
                f.0.write_all(body)?;
                f.span(11, *span)
            }
            Fact::Module {
                name,
                declaration_only,
            } => {
                f.number(1, 5u8)?;
                f.text(2, name)?;
                f.number(3, *declaration_only)
            }
        }
    }
}
