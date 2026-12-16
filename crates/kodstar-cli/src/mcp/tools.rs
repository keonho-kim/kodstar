// Purpose: MCP 도구 목록과 권한별 입력을 기존 엔진 명령으로 변환한다.
// Pattern: Boundary Parser.
// Usage: MCP ServerHandler의 tools/list와 tools/call이 같은 명세를 사용한다.
// Related: crates/kodstar-cli/src/mcp/mod.rs, crates/kodstar-cli/src/session/query.rs.

use super::schema::{Access, properties};
use crate::session::query;
use kodstar_core::{
    CacheRequest, Command, Error, HistoryRequest, InitOptions, Query, Refresh, Result, Selector,
};
use rmcp::model::JsonObject;
use serde_json::{Value, json};
use std::path::{Component, Path};

fn check_path(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty()
        || path.components().any(|part| {
            !matches!(part, Component::Normal(_))
                || part.as_os_str() == ".git"
                || part.as_os_str() == ".kodstar"
        })
    {
        return Err(Error::argument("expected a project-relative source path"));
    }
    Ok(())
}

pub(super) enum Action {
    Run(Command),
    Uninstall,
}

pub(super) struct Call {
    pub action: Action,
    pub limit: usize,
    pub watch_seconds: Option<u64>,
}

fn confirm(args: &mut JsonObject) -> Result<()> {
    if args.remove("confirm") != Some(Value::Bool(true)) {
        return Err(Error::argument("confirmation required"));
    }
    Ok(())
}

fn flag(args: &mut JsonObject, key: &str) -> bool {
    args.remove(key) == Some(Value::Bool(true))
}

pub(super) fn parse(name: &str, mut args: JsonObject, access: Access) -> Result<Call> {
    let schema = properties(name, access);
    if !access.allows(name) {
        return Err(Error::argument("tool unavailable"));
    }
    for (key, value) in &args {
        let field = schema
            .get(key)
            .ok_or_else(|| Error::argument("unsupported or unauthorized tool parameter"))?;
        if (field["type"] == "string" && !value.is_string())
            || (field["type"] == "boolean" && !value.is_boolean())
            || (field["type"] == "integer" && !value.is_u64())
            || value.is_null()
            || value.as_str() == Some("")
            || field["enum"]
                .as_array()
                .is_some_and(|values| !values.contains(value))
        {
            return Err(Error::argument(format!("invalid {key}")));
        }
    }
    let all = name != "cache" && flag(&mut args, "all");
    if all && args.contains_key("limit") {
        return Err(Error::argument("limit and all conflict"));
    }
    let limit = match args.remove("limit") {
        None if all => 200,
        None => 50,
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=200).contains(n))
            .ok_or_else(|| Error::argument("limit must be 1..200"))? as usize,
    };
    let invalid = |_: serde_json::Error| Error::argument("invalid tool arguments");
    let watch_seconds = args.get("seconds").and_then(Value::as_u64);
    let verb = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let command = match name {
        "uninstall" => {
            if args.remove("confirm") != Some(json!("remove_all_histories")) {
                return Err(Error::argument("uninstall confirmation required"));
            }
            return Ok(Call {
                action: Action::Uninstall,
                limit,
                watch_seconds,
            });
        }
        "init" => {
            confirm(&mut args)?;
            Command::Init(InitOptions {
                path: None,
                full: flag(&mut args, "full"),
                verify: flag(&mut args, "verify"),
            })
        }
        "watch" if matches!(watch_seconds, Some(1..=60)) => Command::Watch,
        "watch" => return Err(Error::argument("seconds must be 1..60")),
        "branch" => {
            let branch = args.remove("name");
            let required = || {
                branch
                    .as_ref()
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| Error::argument("missing branch name"))
            };
            if matches!(verb.as_str(), "switch" | "delete") {
                confirm(&mut args)?;
            }
            Command::History(match verb.as_str() {
                "list" if branch.is_none() => HistoryRequest::Branches,
                "create" => HistoryRequest::CreateBranch { name: required()? },
                "switch" => HistoryRequest::SwitchBranch { name: required()? },
                "delete" => HistoryRequest::DeleteBranch { name: required()? },
                _ => return Err(Error::argument("invalid branch operation")),
            })
        }
        "cache" => {
            let all = flag(&mut args, "all");
            let dry_run = flag(&mut args, "dry_run");
            let request = match verb.as_str() {
                "list" if !dry_run && all => CacheRequest::List,
                "list" if !dry_run => CacheRequest::ListProject,
                "clean" if !dry_run => {
                    confirm(&mut args)?;
                    CacheRequest::Clean { all }
                }
                "gc" if !all => {
                    if !dry_run {
                        confirm(&mut args)?;
                    }
                    CacheRequest::Gc { dry_run }
                }
                _ => return Err(Error::argument("invalid cache operation")),
            };
            Command::Cache {
                request,
                refresh: Refresh::None,
            }
        }
        "languages" => Command::Languages {
            refresh: args
                .remove("refresh")
                .map(serde_json::from_value)
                .transpose()
                .map_err(invalid)?
                .unwrap_or(Refresh::Metadata),
        },
        "status" | "doctor" => Command::Status {
            doctor: name == "doctor",
            refresh: args
                .remove("refresh")
                .map(serde_json::from_value)
                .transpose()
                .map_err(invalid)?
                .unwrap_or(if name == "doctor" {
                    Refresh::Metadata
                } else {
                    Refresh::None
                }),
        },
        "history" => {
            if matches!(verb.as_str(), "restore" | "upgrade") {
                confirm(&mut args)?;
            }
            if let Some(path) = args.get("path").and_then(Value::as_str) {
                check_path(Path::new(path))?;
            }
            if verb == "graph_diff" {
                args.insert("limit".into(), json!(if all { 0 } else { limit }));
            } else if all && verb != "list" && verb != "diff" {
                return Err(Error::argument("all requires a read operation"));
            }
            let request: HistoryRequest =
                serde_json::from_value(Value::Object(args)).map_err(invalid)?;
            match request {
                HistoryRequest::List { .. } | HistoryRequest::GraphDiff { .. } => {}
                HistoryRequest::Diff { .. } if access >= Access::Source => {}
                HistoryRequest::Save { .. }
                | HistoryRequest::Restore { .. }
                | HistoryRequest::Upgrade
                    if access >= Access::Write => {}
                _ => return Err(Error::argument("history operation unavailable")),
            }
            Command::History(request)
        }
        _ => {
            let mut opts = JsonObject::new();
            for key in [
                "refresh",
                "revision",
                "direction",
                "relations",
                "depth",
                "transitive",
                "max_nodes",
                "sites",
                "members",
                "include_candidates",
                "include_external",
            ] {
                if let Some(value) = args.remove(key) {
                    opts.insert(key.into(), value);
                }
            }
            if all {
                opts.insert("all".into(), json!(true));
            } else {
                opts.insert("limit".into(), json!(limit));
            }
            if let Some(path) = args.get("file").and_then(Value::as_str) {
                check_path(Path::new(path))?;
            }
            let kind = match name {
                "trace" => {
                    for key in ["from", "to"] {
                        let raw = args
                            .get(key)
                            .and_then(Value::as_str)
                            .ok_or_else(|| Error::argument("missing path selector"))?;
                        check_path(&Selector::parse(raw)?.file)?;
                    }
                    "path"
                }
                "search" => {
                    if let Some(mode) = args
                        .remove("mode")
                        .and_then(|v| v.as_str().map(String::from))
                        && mode != "exact"
                    {
                        args.insert(mode, json!(true));
                    }
                    "search"
                }
                "impact" if args.contains_key("since") => "changes",
                _ => name,
            };
            if name != "inspect" {
                args.insert("kind".into(), json!(kind));
            }
            let query = query::parse(
                serde_json::from_value(Value::Object(args)).map_err(invalid)?,
                serde_json::from_value(Value::Object(opts)).map_err(invalid)?,
            )?;
            if matches!(query.query, Query::Changes { .. }) && query.options.revision.is_some() {
                return Err(Error::argument("since conflicts with revision"));
            }
            Command::Query(Box::new(query))
        }
    };
    Ok(Call {
        action: Action::Run(command),
        limit,
        watch_seconds,
    })
}
