// Purpose: Isolate invalid preprocessor-only text guarded by an integer comparison.
// Pattern: Deferred proof against the use-site macro environment.
// Usage: The parser rechecks remaining syntax. The resolver must prove each guard.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/macros/requirements.rs.

use crate::{
    Cancellation, Result,
    domain::{facts::Binding, source::lines::Lines},
};

pub(in crate::infrastructure::parse) fn project(
    source: &[u8],
    limit: usize,
    cancel: &Cancellation,
) -> Result<Option<(Vec<u8>, Vec<Binding>)>> {
    let mut pending = None;
    let mut edits = Vec::new();
    super::directives::visit(source, cancel, |range, raw| {
        let text = raw.trim_ascii();
        if let Some((start, end, key, value)) = pending.take()
            && text == "endif"
        {
            let body = source[end..range.start].trim_ascii();
            // Accept only a single non-statement line. Never discard a declaration,
            // a complete expression, a control block or a nested directive.
            if !body.is_empty()
                && body
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || b" _()+-\t".contains(b))
                && body.last().is_some_and(u8::is_ascii_alphabetic)
                && body
                    .split(|c| c.is_ascii_whitespace())
                    .filter(|w| !w.is_empty())
                    .count()
                    >= 4
                && edits.len() <= 128
            {
                edits.push((start, end, range.start, key, value));
            }
        }
        if let Some(expr) = text
            .strip_prefix("if")
            .filter(|s| s.starts_with(char::is_whitespace))
            && let Some((key, value)) = expr.split_once("!=")
        {
            let key = key.trim_ascii();
            let value = value.trim_ascii();
            if (1..=128).contains(&key.len())
                && !key.as_bytes()[0].is_ascii_digit()
                && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                && value.parse::<u32>().is_ok_and(|n| n.to_string() == value)
            {
                pending = Some((range.start, range.end, key.to_owned(), value.to_owned()));
            }
        }
        Ok(())
    })?;
    if edits.is_empty() || edits.len() > 128 {
        return Ok(None);
    }
    let Some(lines) = Lines::new(source, limit) else {
        return Ok(None);
    };
    let mut bytes = source.to_owned();
    let mut guards = Vec::new();
    for (start, end, last, key, value) in edits {
        super::mask(&mut bytes[end..last]);
        guards.push(Binding {
            scope: 0,
            name: format!("@native-macro:{key}"),
            target: None,
            module: Some(value),
            imported_name: None,
            type_name: None,
            kind: "native_excluded_guard",
            span: lines.span(start, end),
        });
    }
    Ok(Some((bytes, guards)))
}
