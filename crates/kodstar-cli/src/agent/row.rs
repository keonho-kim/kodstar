// Purpose: 에이전트가 다음 질의에 재사용할 심볼 위치와 관계 근거를 직렬화한다.
// Pattern: Borrowed Projection.
// Usage: CLI와 MCP가 한도 검사와 응답 직렬화에 같은 빌린 행을 사용한다.
// Related: crates/kodstar-cli/src/agent.rs, crates/kodstar-core/src/domain/results.rs.

use kodstar_core::{OverviewRow, QueryRow, Symbol};
use serde::{Serialize, Serializer, ser::SerializeMap};

struct Definition<'a> {
    symbol: &'a Symbol,
    detail: bool,
}

impl Serialize for Definition<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let s = self.symbol;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("file", &s.file)?;
        if let Some(encoding) = &s.file_encoding {
            map.serialize_entry("file_encoding", encoding)?
        }
        // The same selector can be passed straight to inspect and impact.
        map.serialize_entry("name", &s.qualified_name)?;
        map.serialize_entry("at", &[s.definition.line, s.definition.column])?;
        if self.detail {
            map.serialize_entry("kind", &s.kind)?;
        }
        if self.detail && !s.signature.is_empty() {
            map.serialize_entry("signature", &s.signature)?
        }
        if let Some(condition) = &s.condition {
            map.serialize_entry("condition", condition)?
        }
        if !s.definitions.is_empty() {
            map.serialize_entry("additional_definitions", &s.definitions.len())?
        }
        map.end()
    }
}

pub(super) struct Row<'a> {
    pub row: &'a QueryRow,
    pub explain: bool,
}

impl Serialize for Row<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.row {
            QueryRow::Symbol(s) => Definition {
                symbol: s,
                detail: true,
            }
            .serialize(serializer),
            QueryRow::Relationship(r) => {
                let mut map = serializer.serialize_map(None)?;
                map.serialize_entry(
                    "source",
                    &Definition {
                        symbol: &r.source,
                        detail: self.explain,
                    },
                )?;
                if let Some(target) = &r.target {
                    map.serialize_entry(
                        "target",
                        &Definition {
                            symbol: target,
                            detail: self.explain,
                        },
                    )?
                }
                if let Some(external) = &r.external {
                    map.serialize_entry("external", external)?
                }
                if let Some(effect) = &r.macro_effect {
                    map.serialize_entry("macro_effect", effect)?
                }
                map.serialize_entry("relation", &r.relation)?;
                map.serialize_entry("direction", r.direction)?;
                map.serialize_entry("resolution", &r.resolution)?;
                if let Some(evidence) = r.path_evidence {
                    map.serialize_entry("path_evidence", evidence)?
                }
                if self.explain && !r.expression.is_empty() {
                    map.serialize_entry("expression", &r.expression)?;
                }
                if self.explain || r.resolution != "resolved" {
                    map.serialize_entry("rule", &r.rule)?;
                    if let Some(reason) = &r.reason {
                        map.serialize_entry("reason", reason)?
                    }
                }
                if let Some(condition) = &r.condition {
                    map.serialize_entry("condition", condition)?
                }
                if r.type_only {
                    map.serialize_entry("type_only", &true)?
                }
                if r.count > 1 {
                    map.serialize_entry("count", &r.count)?
                }
                if r.depth > 1 || r.path_evidence.is_some() {
                    map.serialize_entry("depth", &r.depth)?;
                }
                map.serialize_entry("site", &[r.site.span.line, r.site.span.column])?;
                if r.site.file != r.source.file || r.site.path_encoding.is_some() {
                    map.serialize_entry("site_file", &r.site.file)?;
                    if let Some(encoding) = &r.site.path_encoding {
                        map.serialize_entry("site_encoding", encoding)?;
                    }
                }
                map.end()
            }
            QueryRow::Overview(item) => {
                let mut map = serializer.serialize_map(None)?;
                match item.as_ref() {
                    OverviewRow::Hub { symbol, incoming }
                    | OverviewRow::UnusedCandidate { symbol, incoming } => {
                        let kind = if matches!(item.as_ref(), OverviewRow::Hub { .. }) {
                            "hub"
                        } else {
                            "unused_candidate"
                        };
                        map.serialize_entry("kind", kind)?;
                        map.serialize_entry(
                            "symbol",
                            &Definition {
                                symbol,
                                detail: true,
                            },
                        )?;
                        map.serialize_entry("incoming", incoming)?;
                    }
                    OverviewRow::Module {
                        path,
                        path_encoding,
                        files,
                    } => {
                        map.serialize_entry("kind", "module")?;
                        map.serialize_entry("path", path)?;
                        if let Some(enc) = path_encoding {
                            map.serialize_entry("path_encoding", enc)?;
                        }
                        map.serialize_entry("files", files)?;
                    }
                    OverviewRow::ModuleDependency {
                        from,
                        from_encoding,
                        to,
                        to_encoding,
                        relation,
                        count,
                        ..
                    } => {
                        map.serialize_entry("kind", "module_dependency")?;
                        map.serialize_entry("from", from)?;
                        map.serialize_entry("to", to)?;
                        if let Some(enc) = from_encoding {
                            map.serialize_entry("from_encoding", enc)?;
                        }
                        if let Some(enc) = to_encoding {
                            map.serialize_entry("to_encoding", enc)?;
                        }
                        map.serialize_entry("relation", relation)?;
                        map.serialize_entry("count", count)?;
                    }
                    OverviewRow::PackageDependency {
                        from,
                        to,
                        relation,
                        count,
                        ..
                    } => {
                        map.serialize_entry("kind", "package_dependency")?;
                        map.serialize_entry("from", from)?;
                        map.serialize_entry("to", to)?;
                        map.serialize_entry("relation", relation)?;
                        map.serialize_entry("count", count)?;
                    }
                    OverviewRow::ImportCycle { files, sample } => {
                        map.serialize_entry("kind", "import_cycle")?;
                        map.serialize_entry("files", files)?;
                        map.serialize_entry("sample", &sample[..sample.len().min(5)])?;
                    }
                }
                map.end()
            }
            _ => self.row.serialize(serializer),
        }
    }
}
