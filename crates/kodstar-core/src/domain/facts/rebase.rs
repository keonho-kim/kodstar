// Purpose: 구문 조각의 로컬 ID와 위치를 원본 파일 좌표로 환산.
// Pattern: Simple Module.
// Usage: C 선언 구간과 내장 클라이언트 스크립트의 추출 콜백이 호출.
// Related: crates/kodstar-core/src/infrastructure/formats/components/ejs/mod.rs, crates/kodstar-core/src/infrastructure/formats/components/astro.rs, crates/kodstar-core/src/domain/facts.rs.

use crate::domain::diagnostics::{Error, ErrorKind, Result};
use crate::domain::facts::Fact;
use crate::domain::source::SourceSpan;

pub(crate) fn add(value: u32, offset: u32) -> Result<u32> {
    value
        .checked_add(offset)
        .ok_or_else(|| Error::new(ErrorKind::Limit, "source scope identifier overflow"))
}
fn owner(value: u32, offset: u32) -> Result<u32> {
    if value == 0 {
        Ok(0)
    } else {
        add(value, offset)
    }
}
fn scope(value: u32, offset: u32, root: u32) -> Result<u32> {
    if value == 0 {
        Ok(root)
    } else {
        add(value, offset)
    }
}
pub(crate) fn position(span: &mut SourceSpan, origin: SourceSpan) {
    span.start_byte += origin.start_byte;
    span.end_byte += origin.start_byte;
    if span.line == 1 {
        span.column += origin.column - 1;
    }
    if span.end_line == 1 {
        span.end_column += origin.column - 1;
    }
    span.line += origin.line - 1;
    span.end_line += origin.line - 1;
}
pub(crate) fn fact(
    fact: &mut Fact,
    offset: u32,
    root: u32,
    origin: SourceSpan,
    maximum: &mut u32,
) -> Result<bool> {
    match fact {
        Fact::Program { owner, span, .. } => {
            *owner = add(*owner, offset)?;
            position(span, origin);
        }
        Fact::Scope(value) => {
            if value.local_id == 0 {
                return Ok(false);
            }
            value.local_id = add(value.local_id, offset)?;
            *maximum = (*maximum).max(value.local_id);
            value.parent = value.parent.map(|p| scope(p, offset, root)).transpose()?;
            position(&mut value.span, origin);
        }
        Fact::Definition(value) => {
            if value.local_id == 0 {
                return Ok(false);
            }
            value.local_id = add(value.local_id, offset)?;
            // An inline client module is not the enclosing template's public module.
            if root != 0 {
                value.exported = false;
            }
            *maximum = (*maximum).max(value.local_id);
            value.scope = scope(value.scope, offset, root)?;
            value.owner = value.owner.map(|p| owner(p, offset)).transpose()?;
            position(&mut value.span, origin);
        }
        Fact::Binding(value) => {
            value.scope = scope(value.scope, offset, root)?;
            value.target = value.target.map(|p| owner(p, offset)).transpose()?;
            position(&mut value.span, origin);
        }
        Fact::Use(value) => {
            value.source = owner(value.source, offset)?;
            value.scope = scope(value.scope, offset, root)?;
            value.remap_local_target(|local| owner(local, offset))?;
            position(&mut value.span, origin);
        }
        Fact::Module { .. } => return Ok(false),
    }
    Ok(true)
}

/// Restore a projected event, including callable-relative byte offsets.
pub(crate) fn restore(item: &mut Fact, map: impl Fn(SourceSpan) -> SourceSpan) -> Result<()> {
    let Some(span) = super::append::span(item) else {
        return Ok(());
    };
    let original = map(span);
    if let Fact::Program { body, .. } = item {
        use prost::Message;
        let mut program = crate::domain::program::Program::decode(body.as_slice())
            .map_err(|e| Error::caused_by("restore projected call frames", e))?;
        let relocate = |site: &mut u32| -> Result<()> {
            let at = span.start_byte + *site as usize;
            let target = map(SourceSpan {
                start_byte: at,
                end_byte: at,
                ..span
            });
            *site = u32::try_from(target.start_byte.saturating_sub(original.start_byte))
                .map_err(|_| Error::operation("invalid call offset after source projection"))?;
            Ok(())
        };
        if let Some(site) = &mut program.producer {
            relocate(site)?;
        }
        for args in &mut program.arguments {
            for pair in args
                .producers
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .chain(args.references.as_chunks_mut::<2>().0)
            {
                relocate(&mut pair[1])?;
            }
        }
        for term in program.transfers_mut() {
            for g in &mut term.guards {
                if let Some(site) = &mut g.producer {
                    relocate(site)?;
                }
            }
            for frame in &mut term.through {
                relocate(&mut frame.site)?;
            }
        }
        for relay in &mut program.relays {
            relocate(&mut relay.site)?;
        }
        *body = program.encode_to_vec();
    }
    super::append::set_span(item, original);
    Ok(())
}
