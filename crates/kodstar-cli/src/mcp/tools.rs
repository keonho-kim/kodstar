// Purpose: 검증한 MCP 동작을 공통 엔진 요청에 연결하고 경로와 승인을 확인한다.
// Pattern: Boundary Parser.
// Usage: 요청 실행기가 작업자를 할당하기 전에 호출한다.
// Related: crates/kodstar-cli/src/mcp/schema.rs, crates/kodstar-cli/src/search.rs, crates/kodstar-cli/src/mcp/host.rs.

use super::schema::Catalog;
use crate::{manage::Manage, search::Search};
use kodstar_core::{Command, Query};
use rmcp::model::JsonObject;
use serde_json::{Value, json};
use std::path::Path;

pub(super) enum Action {
    Run(Command),
    Uninstall,
}
pub(super) struct Call {
    pub action: Action,
    pub watch_seconds: Option<u64>,
}

fn check_path(field: &str, path: &Path) -> Result<(), String> {
    kodstar_core::validate_project_path(path)
        .map_err(|_| format!("Use a project-relative {field} without .., .git or .kodstar."))
}

pub(super) fn parse(name: &str, args: JsonObject, catalog: &Catalog) -> Result<Call, String> {
    let (action, mut p) = catalog.decode(name, args)?;
    if name == "search" {
        let params: Search =
            serde_json::from_value(Value::Object(p)).map_err(|_| "Check search params.")?;
        if let Some(path) = &params.file {
            check_path("file", path)?;
        }
        let command = params.command(action).map_err(|_| match action {
            "trace" => "Supply from and to as file::qualified_name.",
            "find" => "Supply name.",
            "inspect" => {
                "Supply file. For explain or flow add name. For files omit name. Use at only with name."
            }
            "impact" => "Supply file and use at only with name.",
            _ => "Check the selected action and options.",
        })?;
        if let Command::Query(q) = &command
            && let Query::Path { from, to } = &q.query
        {
            check_path("from", &from.file)?;
            check_path("to", &to.file)?;
        }
        return Ok(Call {
            action: Action::Run(command),
            watch_seconds: None,
        });
    }
    let confirm = p.remove("confirm");
    if action == "uninstall" {
        if confirm != Some(json!("remove_kodstar")) {
            return Err("Uninstall requires explicit approval and confirm=remove_kodstar.".into());
        }
        return Ok(Call {
            action: Action::Uninstall,
            watch_seconds: None,
        });
    }
    let watch_seconds = if action == "watch" {
        Some(
            p.remove("seconds")
                .and_then(|v| v.as_u64())
                .ok_or("Supply seconds for watch.")?,
        )
    } else {
        None
    };
    let params: Manage =
        serde_json::from_value(Value::Object(p)).map_err(|_| "Check management params.")?;
    if (matches!(action, "init" | "cache-clean") || action == "cache-gc" && !params.dry_run)
        && confirm != Some(Value::Bool(true))
    {
        return Err("Explicit approval and confirm=true are required.".into());
    }
    Ok(Call {
        action: Action::Run(params.command(action).map_err(|_| "Action unavailable.")?),
        watch_seconds,
    })
}
