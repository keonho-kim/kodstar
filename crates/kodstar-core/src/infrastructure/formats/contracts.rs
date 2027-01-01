// Purpose: Convert data and service contracts to file-local syntax facts.
// Pattern: Adapter.
// Usage: The extraction worker selects this adapter by input language.
// Related: crates/kodstar-core/src/application/analysis/extraction.rs, crates/kodstar-core/src/infrastructure/formats/contracts/sql.rs.

pub(crate) mod css;
mod graphql;
mod protobuf;
pub(crate) mod sql;

use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
    facts::{Definition, Fact},
    languages::Language,
    semantic::{Key, Space},
    source::{SourceSpan, lines::Lines},
    symbols::SymbolKind,
};
use std::path::Path;

struct Contract<'a> {
    next: u32,
    cancel: &'a Cancellation,
    emit: &'a mut dyn FnMut(Fact) -> Result<()>,
    lines: Lines,
    source: &'a str,
}

impl Contract<'_> {
    fn define(&mut self, name: &str, key: Key, kind: SymbolKind, span: SourceSpan) -> Result<u32> {
        self.cancel.check()?;
        let qualified = key.qualified();
        if qualified.len() > 512
            || name.is_empty()
            || name.len() > 512
            || qualified.chars().any(char::is_control)
        {
            return Err(Error::input(
                "parse_failed",
                "invalid contract identifier",
                Some(span.line),
            ));
        }
        let id = self.next;
        self.next += 1;
        (self.emit)(Fact::Definition(Definition {
            local_id: id,
            owner: Some(0),
            scope: 0,
            name: name.into(),
            qualified_name: qualified,
            kind,
            signature: String::new(),
            condition: None,
            span,
            exported: true,
        }))?;
        (self.emit)(key.provider(id, span))?;
        Ok(id)
    }
    fn reference(&mut self, source: u32, key: Key, span: SourceSpan) -> Result<()> {
        self.cancel.check()?;
        (self.emit)(key.usage(source, 0, span, None))
    }
    fn api(&mut self) -> Result<()> {
        let document: serde_json::Value = yaml_serde::from_str(self.source)
            .map_err(|_| Error::input("parse_failed", "invalid API document", None))?;
        // Workflow files can have the same basename as a contract.
        if document.get("openapi").is_none()
            && document.get("swagger").is_none()
            && document.get("on").is_some()
            && document.get("jobs").is_some_and(|v| v.is_object())
        {
            return Ok(());
        }
        let paths = document
            .get("paths")
            .and_then(|p| p.as_object())
            .filter(|_| document.get("openapi").is_some() || document.get("swagger").is_some())
            .ok_or_else(|| Error::input("parse_failed", "missing API version or paths", None))?;
        for (path, ops) in paths {
            if !path.starts_with('/') || path.contains(['?', '#']) {
                continue;
            }
            let Some(verbs) = ops.as_object() else {
                continue;
            };
            let offset = self.source.find(path).ok_or_else(|| {
                Error::input("parse_failed", "escaped API path has no source range", None)
            })?;
            let span = self.lines.span(offset, offset + path.len());
            for (verb, operation) in verbs {
                if !matches!(
                    verb.as_str(),
                    "get" | "post" | "put" | "delete" | "patch" | "head" | "options" | "trace"
                ) {
                    continue;
                }
                let key = format!("{} {path}", verb.to_ascii_uppercase());
                let name = operation
                    .get("operationId")
                    .and_then(|id| id.as_str())
                    .unwrap_or(&key);
                let id = self.define(name, Space::Api.key(&key), SymbolKind::Function, span)?;
                self.reference(id, Space::Handler.key(key), span)?;
            }
        }
        Ok(())
    }
}

pub(crate) fn extract(
    language: Language,
    path: &Path,
    source: &[u8],
    cancel: &Cancellation,
    emit: &mut dyn FnMut(Fact) -> Result<()>,
) -> Result<()> {
    cancel.check()?;
    let text = std::str::from_utf8(source)
        .map_err(|_| Error::input("parse_failed", "non-UTF-8 contract", None))?;
    if source.len() > 2 * 1024 * 1024 {
        return Err(Error::input(
            "parse_failed",
            "contract exceeds parser budget",
            None,
        ));
    }
    let lines = Lines::new(source, 4 * 1024 * 1024)
        .ok_or_else(|| Error::input("parse_failed", "contract line index exceeds budget", None))?;
    crate::infrastructure::parse::file_root(path, source, emit)?;
    let mut contract = Contract {
        next: 1,
        lines,
        source: text,
        cancel,
        emit,
    };
    match language {
        Language::OpenApi => contract.api(),
        Language::Css => contract.css(),
        Language::Graphql => contract.graphql(),
        Language::Sql => contract.sql(),
        Language::Protobuf => contract.protobuf(),
        _ => Err(Error::operation("unexpected contract language")),
    }
}
