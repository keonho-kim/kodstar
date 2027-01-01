// Purpose: clap 입력을 명시적인 엔진 요청과 출력 형식으로 변환.
// Pattern: Boundary Parser.
// Usage: main이 파싱한 인자를 실행 경계에 전달.
// Related: crates/kodstar-cli/src/args.rs, crates/kodstar-cli/src/run.rs.

use clap::ArgMatches;
use kodstar_core::{Command, Error, ProjectOptions, Refresh, Result, SettingsOverrides};
use std::num::NonZeroUsize;

#[derive(Clone, Copy)]
pub(crate) enum Format {
    Text,
    Jsonl,
}

pub(crate) enum Invocation {
    Run {
        command: Command,
        project: ProjectOptions,
        format: Option<Format>,
        yes: bool,
    },
    Mcp(crate::mcp::Options),
    Install,
    Uninstall {
        yes: bool,
    },
}

impl Invocation {
    pub(crate) fn parse(matches: &ArgMatches) -> Result<Self> {
        let (name, outer) = matches
            .subcommand()
            .ok_or_else(|| Error::argument("a command is required"))?;
        let group = name;
        let (name, args) = match group {
            "serve" => return Ok(Self::Mcp(crate::mcp::Options::parse(outer)?)),
            "__install" => return Ok(Self::Install),
            "search" | "manage" => outer
                .subcommand()
                .ok_or_else(|| Error::argument("missing action"))?,
            _ => (name, outer),
        };
        if name == "uninstall" {
            return Ok(Self::Uninstall {
                yes: flag(args, "yes"),
            });
        }
        let format = match value::<String>(args, "format").as_deref() {
            Some("json") => None,
            Some("jsonl") => Some(Format::Jsonl),
            _ => Some(Format::Text),
        };
        if format.is_none()
            && value::<usize>(args, "limit").is_some_and(|n| n > crate::agent::MAX_ROWS)
        {
            return Err(Error::argument(
                "JSON limit exceeds 200. Use --format jsonl --all for a complete export.",
            ));
        }
        let cwd = std::env::current_dir()
            .map_err(|error| Error::caused_by("read current directory", error))?;
        let project = ProjectOptions {
            cwd,
            root: value(args, "root"),
            config: value(args, "config"),
            overrides: SettingsOverrides {
                jobs: value(args, "jobs"),
                memory_budget: value(args, "memory-budget"),
                max_file_bytes: value(args, "max-file-bytes"),
            },
        };
        let command = match group {
            "init" | "manage" => crate::manage::Manage {
                path: value(args, "path"),
                full: flag(args, "full"),
                verify: flag(args, "verify"),
                refresh: refresh(args),
                all: flag(args, "all"),
                dry_run: flag(args, "dry-run"),
            }
            .command(name)?,
            "search" => crate::search::Search {
                file: value(args, "file"),
                name: value(args, "name"),
                at: value(args, "at"),
                from: value(args, "from"),
                to: value(args, "to"),
                mode: value(args, "mode"),
                view: value(args, "view"),
                direction: value(args, "direction"),
                relations: args
                    .try_get_many("relation")
                    .ok()
                    .flatten()
                    .map(|v| v.copied().collect())
                    .unwrap_or_default(),
                limit: value::<usize>(args, "limit").and_then(NonZeroUsize::new),
                all: flag(args, "all"),
                max_nodes: value(args, "max-nodes"),
                depth: value(args, "depth"),
                transitive: flag(args, "transitive"),
                refresh: refresh(args),
                members: flag(args, "members"),
                sites: flag(args, "sites"),
                include_external: flag(args, "include-external"),
                evidence: value(args, "evidence").unwrap_or_default(),
            }
            .command(name)?,
            _ => return Err(Error::argument("unknown command")),
        };
        Ok(Self::Run {
            yes: flag(args, "yes"),
            project,
            command,
            format,
        })
    }
}

fn value<T: Clone + Send + Sync + 'static>(args: &ArgMatches, name: &str) -> Option<T> {
    args.try_get_one::<T>(name).ok().flatten().cloned()
}

fn flag(args: &ArgMatches, name: &str) -> bool {
    value(args, name).unwrap_or(false)
}

fn refresh(args: &ArgMatches) -> Refresh {
    if flag(args, "no-refresh") {
        Refresh::None
    } else if flag(args, "verify") {
        Refresh::Verify
    } else {
        Refresh::Metadata
    }
}
