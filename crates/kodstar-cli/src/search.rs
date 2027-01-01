// Purpose: CLI와 MCP에서 같은 검색 동작과 기본값을 엔진 명령으로 해석한다.
// Pattern: Boundary Parser.
// Usage: invocation과 MCP tools가 검증된 인자를 전달한다.
// Related: crates/kodstar-cli/src/args/queries.rs, crates/kodstar-cli/src/mcp/tools.rs, crates/kodstar-core/src/domain/query/validation.rs.

use kodstar_core::{
    Command, Depth, Direction, Error, Evidence, Limit, Query, QueryOptions, QueryRequest, Refresh,
    RelationKind, Result, Selector,
};
use serde::Deserialize;
use std::{num::NonZeroUsize, path::PathBuf};

pub(crate) const ACTIONS: &[&str] = &[
    "map", "find", "inspect", "impact", "trace", "unused", "status",
];
pub(crate) const MODES: &[&str] = &["exact", "prefix", "ranked"];
pub(crate) const VIEWS: &[&str] = &["files", "explain", "flow"];

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Search {
    pub name: Option<String>,
    pub mode: Option<String>,
    pub file: Option<PathBuf>,
    pub at: Option<(usize, usize)>,
    pub view: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub refresh: Refresh,
    pub relations: Vec<RelationKind>,
    pub direction: Option<Direction>,
    pub depth: Option<NonZeroUsize>,
    pub transitive: bool,
    pub max_nodes: Option<usize>,
    pub members: bool,
    pub sites: bool,
    pub evidence: Evidence,
    pub include_external: bool,
    pub limit: Option<NonZeroUsize>,
    #[serde(skip)]
    pub all: bool,
}

impl Search {
    pub(crate) fn command(self, action: &str) -> Result<Command> {
        let missing = |what| Error::argument(format!("missing {what}"));
        if self.depth.is_some() && self.transitive {
            return Err(Error::argument("choose depth or transitive"));
        }
        if self.at.is_some() && self.name.is_none() {
            return Err(Error::argument("at requires a name"));
        }
        let query = match action {
            "status" => {
                return Ok(Command::Status {
                    doctor: false,
                    refresh: self.refresh,
                });
            }
            "map" => Query::Overview,
            "unused" => Query::Unused,
            "find" => {
                let name = self.name.ok_or_else(|| missing("name"))?;
                match self.mode.as_deref() {
                    Some("prefix") => Query::Search { name, prefix: true },
                    Some("ranked") => Query::RankedSearch { text: name },
                    None if !name.contains("::") && name.contains(char::is_whitespace) => {
                        Query::RankedSearch { text: name }
                    }
                    None | Some("exact") => Query::Search {
                        name,
                        prefix: false,
                    },
                    _ => return Err(Error::argument("unknown find mode")),
                }
            }
            "inspect" => {
                let file = self.file.ok_or_else(|| missing("file"))?;
                match (self.view.as_deref(), self.name) {
                    (None, None) => Query::Symbols { file },
                    (Some("files"), None) => Query::Files { file },
                    (None | Some("explain" | "flow"), Some(name)) => {
                        let selector = Selector {
                            file,
                            name,
                            at: self.at,
                        };
                        if self.view.as_deref() == Some("flow") {
                            Query::Flow { selector }
                        } else if self.view.is_some() {
                            Query::Explain { selector }
                        } else {
                            Query::Related { selector }
                        }
                    }
                    _ => {
                        return Err(Error::argument(
                            "files takes a file alone. explain and flow require file and name",
                        ));
                    }
                }
            }
            "impact" => Query::Impact {
                file: self.file.ok_or_else(|| missing("file"))?,
                name: self.name,
                at: self.at,
            },
            "trace" => Query::Path {
                from: Selector::parse(&self.from.ok_or_else(|| missing("from"))?)?,
                to: Selector::parse(&self.to.ok_or_else(|| missing("to"))?)?,
            },
            _ => return Err(Error::argument("unknown search action")),
        };
        let options = QueryOptions {
            refresh: self.refresh,
            relations: self.relations,
            direction: self.direction,
            depth: if self.transitive {
                Depth::Transitive
            } else {
                self.depth.map_or(Depth::Default, Depth::Bounded)
            },
            max_nodes: match self.max_nodes {
                None => Limit::Default,
                Some(n) => NonZeroUsize::new(n).map_or(Limit::Unlimited, Limit::Count),
            },
            limit: if self.all {
                Limit::Unlimited
            } else {
                self.limit.map_or(Limit::Default, Limit::Count)
            },
            sites: self.sites,
            members: self.members,
            evidence: self.evidence,
            include_external: self.include_external,
        };
        Ok(Command::Query(Box::new(QueryRequest { query, options })))
    }
}
