// Purpose: CLI와 MCP가 승인한 관리 동작을 같은 엔진 명령으로 변환한다.
// Pattern: Boundary Parser.
// Usage: 경로와 권한, 감시 수명은 호출자가 확정한다.
// Related: crates/kodstar-cli/src/invocation.rs, crates/kodstar-cli/src/mcp/tools.rs.

use kodstar_core::{CacheRequest, Command, Error, InitOptions, Refresh, Result};
use serde::Deserialize;
use std::path::PathBuf;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Manage {
    #[serde(skip)]
    pub path: Option<PathBuf>,
    pub full: bool,
    pub verify: bool,
    pub refresh: Refresh,
    pub all: bool,
    pub dry_run: bool,
}

impl Manage {
    pub(crate) fn command(self, action: &str) -> Result<Command> {
        Ok(match action {
            "init" => Command::Init(InitOptions {
                path: self.path,
                full: self.full,
                verify: self.verify,
            }),
            "doctor" => Command::Status {
                doctor: true,
                refresh: self.refresh,
            },
            "languages" => Command::Languages {
                refresh: self.refresh,
            },
            "watch" => Command::Watch,
            "cache-list" => Command::Cache {
                request: if self.all {
                    CacheRequest::List
                } else {
                    CacheRequest::ListProject
                },
                refresh: self.refresh,
            },
            "cache-clean" => Command::Cache {
                request: CacheRequest::Clean { all: self.all },
                refresh: Refresh::None,
            },
            "cache-gc" => Command::Cache {
                request: CacheRequest::Gc {
                    dry_run: self.dry_run,
                },
                refresh: Refresh::None,
            },
            _ => return Err(Error::argument("unknown management action")),
        })
    }
}
