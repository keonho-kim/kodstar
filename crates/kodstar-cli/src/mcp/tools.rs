// Purpose: 검증한 MCP 인자를 코어 명령으로 변환하고 실행 전 확인을 요구한다.
// Pattern: Boundary Parser.
// Usage: MCP ServerHandler가 작업자를 할당하기 전에 호출한다.
// Related: crates/kodstar-cli/src/mcp/schema.rs, crates/kodstar-cli/src/session/query.rs, crates/kodstar-cli/src/mcp/host.rs.

use super::schema::{self, Access};
use crate::session::query;
use kodstar_core::{CacheRequest, Command, InitOptions, Refresh, Selector};
use rmcp::model::JsonObject;
use serde_json::{Value, json};
use std::path::{Component, Path};

// Only trusted field names and fixed guidance may cross the MCP error boundary.
// Never format user input, serde errors or engine diagnostics into these messages.
type Input<T> = Result<T, String>;

fn check_path(field: &'static str, path: &Path) -> Input<()> {
    if path.as_os_str().is_empty()
        || path.components().any(|part| {
            !matches!(part, Component::Normal(_))
                || part.as_os_str() == ".git"
                || part.as_os_str() == ".kodstar"
        })
    {
        return Err(format!(
            "Use a project-relative {field} without .., .git or .kodstar."
        ));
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

fn confirm(args: &mut JsonObject) -> Input<()> {
    if args.remove("confirm") != Some(Value::Bool(true)) {
        return Err(
            "This operation requires explicit approval before setting confirm=true.".into(),
        );
    }
    Ok(())
}

pub(super) fn parse(name: &str, mut args: JsonObject, access: Access) -> Input<Call> {
    schema::validate(name, access, &args)?;
    let all = name != "cache" && args.remove("all") == Some(Value::Bool(true));
    if all && args.contains_key("limit") {
        return Err("Omit limit when all=true.".into());
    }
    let limit = args
        .remove("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(if all { 200 } else { 50 }) as usize;
    let watch_seconds = args.get("seconds").and_then(Value::as_u64);
    let command = match name {
        "uninstall" => {
            if args.remove("confirm") != Some(json!("remove_kodstar")) {
                return Err("Uninstall requires explicit confirmation.".into());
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
                full: args.remove("full") == Some(Value::Bool(true)),
                verify: args.remove("verify") == Some(Value::Bool(true)),
            })
        }
        "watch" => Command::Watch,
        "cache" => {
            let all = args.remove("all") == Some(Value::Bool(true));
            let dry_run = args.remove("dry_run") == Some(Value::Bool(true));
            let request = match args.remove("action").as_ref().and_then(Value::as_str) {
                Some("list") if !dry_run && all => CacheRequest::List,
                Some("list") if !dry_run => CacheRequest::ListProject,
                Some("clean") if !dry_run => {
                    confirm(&mut args)?;
                    CacheRequest::Clean { all }
                }
                Some("gc") if !all => {
                    if !dry_run {
                        confirm(&mut args)?;
                    }
                    CacheRequest::Gc { dry_run }
                }
                _ => return Err("Use dry_run only with gc and omit all for gc.".into()),
            };
            Command::Cache {
                request,
                refresh: Refresh::None,
            }
        }
        "languages" | "status" | "doctor" => {
            let refresh = match args.remove("refresh") {
                Some(value) => serde_json::from_value(value)
                    .map_err(|_| "Use none, metadata or verify for refresh.")?,
                None if name == "status" => Refresh::None,
                None => Refresh::default(),
            };
            if name == "languages" {
                Command::Languages { refresh }
            } else {
                Command::Status {
                    doctor: name == "doctor",
                    refresh,
                }
            }
        }
        _ => query_command(name, args, all, limit)?,
    };
    Ok(Call {
        action: Action::Run(command),
        limit,
        watch_seconds,
    })
}

fn query_command(name: &str, mut args: JsonObject, all: bool, limit: usize) -> Input<Command> {
    if args.get("transitive") == Some(&Value::Bool(true)) && args.contains_key("depth") {
        return Err("Omit depth when transitive=true.".into());
    }
    if let Some(path) = args.get("file").and_then(Value::as_str) {
        check_path("file", Path::new(path))?;
    }
    if args.contains_key("at") && !args.contains_key("name") {
        return Err("Supply name with at to select a symbol.".into());
    }
    let kind = match name {
        "trace" => {
            for key in ["from", "to"] {
                let raw = args
                    .get(key)
                    .and_then(Value::as_str)
                    .ok_or("Supply from and to.")?;
                let selector = Selector::parse(raw).map_err(|_| {
                    format!("Use file::qualified-name for {key}, e.g. src/api.rs::run.")
                })?;
                check_path(key, &selector.file)?;
            }
            "path"
        }
        "search" => {
            if let Some(Value::String(mode)) = args.remove("mode")
                && mode != "exact"
            {
                args.insert(mode, json!(true));
            }
            "search"
        }
        "inspect" => {
            inspect_options(&args)?;
            "inspect"
        }
        _ => name,
    };
    if name != "inspect" {
        args.insert("kind".into(), json!(kind));
    }
    let mut opts = JsonObject::new();
    for key in [
        "refresh",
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
    let invalid = |_: serde_json::Error| "Check the fields for the selected query kind.";
    let query = query::parse(
        serde_json::from_value(Value::Object(args)).map_err(invalid)?,
        serde_json::from_value(Value::Object(opts)).map_err(invalid)?,
    )
    .map_err(|_| "Check the selector and traversal options.")?;
    Ok(Command::Query(Box::new(query)))
}

fn inspect_options(args: &JsonObject) -> Input<()> {
    let kind = args.get("kind").and_then(Value::as_str);
    let direction = args.get("direction").and_then(Value::as_str);
    match kind {
        Some("refs") if direction.is_some_and(|d| d != "in") => {
            return Err("For refs omit direction or use in.".into());
        }
        Some("deps") if direction.is_some_and(|d| d != "out") => {
            return Err("For deps omit direction or use out.".into());
        }
        Some("symbols")
            if direction.is_some()
                || args
                    .get("relations")
                    .and_then(Value::as_array)
                    .is_some_and(|v| !v.is_empty())
                || args.get("include_external") == Some(&Value::Bool(true))
                || args.get("include_candidates") == Some(&Value::Bool(true)) =>
        {
            return Err("Omit direction and relationship filters for symbols.".into());
        }
        _ => {}
    }
    if matches!(kind, Some("symbols" | "list"))
        && (args.contains_key("name")
            || args.contains_key("at")
            || args.get("sites") == Some(&Value::Bool(true))
            || args.get("members") == Some(&Value::Bool(true)))
    {
        return Err("For symbols and list omit name, at, sites and members.".into());
    }
    if matches!(kind, Some("symbols" | "list" | "explain"))
        && (args.contains_key("depth")
            || args.get("transitive") == Some(&Value::Bool(true))
            || args.contains_key("max_nodes"))
    {
        return Err("Use depth, transitive and max_nodes only with refs, deps or related.".into());
    }
    Ok(())
}
