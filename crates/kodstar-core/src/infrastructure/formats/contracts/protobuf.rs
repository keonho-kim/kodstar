// Purpose: Collect RPC declarations and their request and response types without running protoc.
// Pattern: Adapter.
// Usage: Contract::protobuf reads one descriptor and its source locations.
// Related: crates/kodstar-core/src/infrastructure/formats/contracts.rs.

use super::{Contract, Error, Result, SymbolKind};
use crate::domain::semantic::Space;
use std::collections::HashMap;

impl Contract<'_> {
    pub(super) fn protobuf(&mut self) -> Result<()> {
        let doc = protox_parse::parse("input.proto", self.source)
            .map_err(|_| Error::input("parse_failed", "invalid protobuf schema", None))?;
        let starts: Vec<_> = std::iter::once(0)
            .chain(memchr::memchr_iter(b'\n', self.source.as_bytes()).map(|i| i + 1))
            .collect();
        let mut positions = HashMap::new();
        for l in doc.source_code_info.iter().flat_map(|info| &info.location) {
            if let [row, col, ..] = l.span.as_slice()
                && let Some(start) = starts.get(*row as usize)
            {
                positions.insert(l.path.as_slice(), *start + *col as usize);
            }
        }
        let locate = |path: &[i32]| {
            positions.get(path).copied().ok_or_else(|| {
                Error::input("parse_failed", "missing protobuf source location", None)
            })
        };
        let prefix = doc
            .package
            .as_ref()
            .map_or(String::new(), |x| format!("{x}."));
        for (i, msg) in doc.message_type.iter().enumerate() {
            let offset = locate(&[4, i as i32, 1])?;
            let name = msg.name();
            self.define(
                name,
                Space::Message.key(format!("{prefix}{name}")),
                SymbolKind::Type,
                self.lines.span(offset, offset + name.len()),
            )?;
        }
        for (i, service) in doc.service.iter().enumerate() {
            for (j, method) in service.method.iter().enumerate() {
                let name = method.name();
                let offset = locate(&[6, i as i32, 2, j as i32, 1])?;
                let span = self.lines.span(offset, offset + name.len());
                let key = format!("{}.{name}", service.name());
                let id = self.define(
                    name,
                    Space::Rpc.key(format!("{prefix}{key}")),
                    SymbolKind::Method,
                    span,
                )?;
                self.reference(id, Space::Grpc.key(format!("{prefix}{key}")), span)?;
                for ty in [method.input_type(), method.output_type()] {
                    let full = if ty.contains('.') {
                        ty.trim_start_matches('.').to_owned()
                    } else {
                        format!("{prefix}{ty}")
                    };
                    self.reference(id, Space::Message.key(&full), span)?;
                }
            }
        }
        Ok(())
    }
}
