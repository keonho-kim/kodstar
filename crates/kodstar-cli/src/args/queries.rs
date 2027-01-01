// Purpose: 에이전트 검색 동작별 위치 인자와 조회 옵션을 정의한다.
// Pattern: CLI Schema.
// Usage: 최상위 명령이 search 그룹을 생성한다.
// Related: crates/kodstar-cli/src/search.rs, crates/kodstar-cli/src/args/options.rs.

use super::options::{self, flag};
use crate::search::{ACTIONS, MODES, VIEWS};
use clap::{Arg, ArgAction, Command, builder::PossibleValuesParser};
use kodstar_core::{Direction, Evidence, RelationKind};

pub(super) fn group() -> Command {
    let actions = ACTIONS.iter().map(|&action| {
        let (help, example) = match action {
            "map" => ("Map modules, dependencies, hubs and import cycles", "map"),
            "find" => ("Find definitions by name. Multiple words use ranked search", "find checkout"),
            "inspect" => ("List definitions in a file or follow links of a named symbol", "inspect src/api.rs checkout"),
            "trace" => ("Trace a shortest static path between file::name selectors", "trace src/api.rs::checkout src/db.rs::save"),
            "impact" => ("Find direct and indirect users of a file or a definition and its members", "impact src/api.rs checkout"),
            "unused" => ("Review internal functions with no known use from outside the set. Dynamic calls may be missing", "unused"),
            "status" => ("Check project freshness and analysis coverage", "status"),
            _ => unreachable!(),
        };
        Command::new(action).about(help)
            .long_about(format!("{help}. Saved edits refresh automatically. Use --no-refresh for a saved snapshot."))
            .after_long_help(format!("Examples:\n  kodstar search {example}\n  kodstar search {example} --no-refresh"))
            .defer(arguments)
    });

    Command::new("search").about("Explore the saved project graph")
        .long_about("Start with map, locate definitions with find, then inspect links, trace paths or estimate impact. Review unused candidates before removing code.")
        .after_long_help("Examples:\n  kodstar search map\n  kodstar search find checkout")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommands(actions)
}

fn arguments(cmd: Command) -> Command {
    let mut cmd = options::format(options::refresh(options::project(cmd, true)));
    if cmd.get_name() == "status" {
        return cmd;
    }
    cmd = options::limits(cmd)
        .arg(Arg::new("max-nodes").long("max-nodes").value_parser(clap::value_parser!(usize))
            .help("Maximum items examined for traversal, ranking, map or unused. Zero disables the node cap"));
    match cmd.get_name() {
        "find" => {
            return cmd
                .arg(
                    Arg::new("name")
                        .required(true)
                        .help("Identifier or quoted keywords"),
                )
                .arg(
                    Arg::new("mode")
                        .long("mode")
                        .value_parser(PossibleValuesParser::new(MODES.iter().copied()))
                        .help("Select exact, prefix or ranked matching"),
                );
        }
        "map" | "unused" => return cmd,
        "trace" => {
            cmd = cmd
                .arg(Arg::new("from").required(true).help("Start file::name"))
                .arg(Arg::new("to").required(true).help("End file::name"))
        }
        _ => {
            cmd =
                options::location(cmd.arg(options::path("file", true)).arg(
                    Arg::new("name").help("Qualified name from find. Omit to select the file"),
                ));
            if cmd.get_name() == "inspect" {
                cmd = cmd.arg(Arg::new("view").long("view").value_parser(PossibleValuesParser::new(VIEWS.iter().copied()))
                    .help("Use files for connected files, explain for symbol evidence, or flow for function, state or contract dependencies"))
                    .arg(flag("members", "Include owned members"));
            }
        }
    }
    if cmd.get_name() != "impact" {
        cmd = cmd.arg(
            Arg::new("direction")
                .long("direction")
                .value_parser(clap::value_parser!(Direction))
                .help("in for callers, out for dependencies, both by default. Trace also accepts undirected"),
        );
    }
    if cmd.get_name() == "inspect" {
        cmd = cmd.arg(
            flag(
                "transitive",
                "Follow indirect links within visit and output limits",
            )
            .conflicts_with("depth"),
        );
    }
    cmd.arg(
        Arg::new("relation")
            .long("relation")
            .action(ArgAction::Append)
            .value_parser(clap::value_parser!(RelationKind))
            .help("Filter links by kind, e.g. calls. Repeat for a union"),
    )
    .arg(
        Arg::new("evidence")
            .long("evidence")
            .value_parser(clap::value_parser!(Evidence))
            .help("standard includes inferred links, strict keeps resolved links, all adds candidates"),
    )
    .arg(flag("include-external", "Include external targets"))
    .arg(flag("sites", "Separate use sites"))
    .arg(
        Arg::new("depth")
            .long("depth")
            .value_parser(clap::value_parser!(std::num::NonZeroUsize))
            .help("Positive hop limit. Inspect defaults to one, trace and impact follow indirect links"),
    )
}
