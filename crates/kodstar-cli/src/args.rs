// Purpose: CLI 명령 트리와 짧은·상세 도움말·버전 구성.
// Pattern: Simple Module.
// Usage: main이 clap 명령을 생성.
// Related: crates/kodstar-cli/src/main.rs, crates/kodstar-cli/src/args/options.rs, crates/kodstar-cli/src/args/queries.rs.

mod options;
mod queries;
#[cfg(test)]
mod tests;
use clap::Command;

pub(crate) fn command() -> Command {
    let initialize = Command::new("init")
        .about("Build or update a local code analysis index")
        .long_about("Create the analysis index in .kodstar/ at the project root. Later runs update changed files incrementally.\n\nFirst initialization asks you to confirm the target directory. Use --yes in non-interactive sessions. The filesystem root is refused.")
        .after_long_help("Examples:\n  kodstar init .\n  kodstar init /work/project --yes --jobs 2 --memory-budget 256MiB\n  kodstar init . --full")
        .defer(initialization_options);
    Command::new("kodstar")
        .about("Local source-code relationship analysis")
        .long_about("Explore code relationships using a local analysis index.\n\nRun \
            init in a project first. Regular project queries synchronize changes before reading the index; \
            --no-refresh skips that synchronization. Help and version output do not initialize a project or \
            create application data.\n\nUse -h for a summary and --help for detailed behavior, options, and \
            examples. Use --verbose true for progress and stage timings. JSON is the default for agent queries.")
        .after_long_help("Examples:\n  kodstar init .\n  kodstar search map\n  kodstar search find caller\n  kodstar search impact src/api.rs")
        .version(format!(
            "{} (engine {})",
            kodstar_core::VERSION,
            kodstar_core::VERSION
        ))
        .arg_required_else_help(true)
        .subcommand_required(false)
        .arg(clap::Arg::new("verbose").long("verbose").global(true)
            .action(clap::ArgAction::Set).num_args(1).value_name("true|false")
            .value_parser(clap::value_parser!(bool)).default_value("false")
            .help("Show progress, stage timings and result counts")
            .long_help("Use --verbose true for progress, stage timings and result counts on stderr. The default is quiet. \
                This option does not change result rows."))
        .arg(clap::Arg::new("licenses").long("licenses").action(clap::ArgAction::SetTrue)
            .help("Print bundled third-party license notices"))
        .subcommand(initialize)
        .subcommand(Command::new("__install").hide(true))
        .subcommand(
            Command::new("serve")
                .about("Serve MCP over stdio or loopback HTTP")
                .long_about("Bind to a project root. The default stdio server exposes one search tool. Use --access write or admin only for approved maintenance. HTTP credentials are written to a private file.")
                .after_long_help("Examples:\n  kodstar serve --root .\n  kodstar serve --root . --transport http --bind 127.0.0.1:8765")
                .defer(server_options),
        )
        .subcommand(queries::group())
        .subcommand(Command::new("manage")
            .about("Inspect diagnostics or maintain the installation")
            .long_about("Run detailed diagnostics, inspect language support, watch edits or maintain local caches and the installation.")
            .after_long_help("Examples:\n  kodstar manage doctor\n  kodstar manage cache-list")
            .defer(management))
}
fn management(cmd: Command) -> Command {
    cmd.subcommand_required(true).arg_required_else_help(true)
        .subcommand(
            Command::new("uninstall")
                .about("Remove KodStar, managed PATH entries and shared application data")
                .long_about("After confirmation, remove the installed executable, managed shell PATH entries, global settings and the shared cache catalog. Project .kodstar/ directories stay in place. To remove their databases, run kodstar manage cache-clean --all first.\n\nActive sessions, unknown data or modified installation records stop removal with a diagnostic.")
                .after_long_help("Examples:\n  kodstar manage uninstall\n  kodstar manage uninstall --yes")
                .arg(options::flag(
                    "yes",
                    "Confirm complete removal without prompting",
                )),
        )
        .subcommand(Command::new("watch")
                .about("Watch saved files and publish successful updates until interrupted")
                .long_about("Watch saved files in an initialized project and refresh the index after changes. Press Ctrl-C to stop. KodStar checks filesystem events against the source tree and rescans after missed events.")
                .after_long_help("Examples:\n  kodstar manage watch\n  kodstar manage watch --root /work/project --format jsonl")
                .defer(|cmd| options::format(options::project(cmd, true))))
        .subcommand(Command::new("languages")
                .about("Show actual language capabilities and limitations")
                .long_about("Report supported inputs, implemented static rules, and known limitations for each language and \
                    format. Grammar registration alone does not imply complete language support.\n\nSynchronize a \
                    selected initialized project first unless --no-refresh is set. Without a selected project, \
                    report global capabilities without creating a project.")
                .after_long_help("Examples:\n  kodstar manage languages\n  kodstar manage languages --format json")
                .defer(project_read))
        .subcommand(Command::new("doctor")
            .about("Check index integrity and locate analysis problems")
            .long_about("Verify the index and list diagnostics. Use --format text for local error details.")
            .after_long_help("Examples:\n  kodstar manage doctor\n  kodstar manage doctor --no-refresh --format text")
            .defer(project_read))
        .subcommands(cache_commands())
}
fn project_read(cmd: Command) -> Command {
    options::format(options::refresh(options::project(cmd, true)))
}

fn initialization_options(cmd: Command) -> Command {
    let cmd = cmd
        .arg(options::flag(
            "yes",
            "Confirm the displayed initialization target without prompting",
        ))
        .arg(options::path("path", false)
            .help("Project directory; defaults to the current directory")
            .long_help("Directory to initialize or update, relative to the current directory or absolute. If --root is \
                also provided, both must resolve to the same directory."))
        .arg(options::flag(
            "full",
            "Re-extract every source into a new committed generation",
        ))
        .arg(options::flag("verify", "Verify source content hashes")
            .long_help("Verify tracked file content hashes instead of relying only on metadata to detect changes. This \
                does not force re-extraction of unchanged files; use --full for that."));
    options::format(options::project(cmd, true))
}

fn server_options(cmd: Command) -> Command {
    use clap::Arg;
    cmd.arg(
        Arg::new("transport")
            .long("transport")
            .help("MCP transport (default stdio)")
            .value_parser(["stdio","http"]),
    )
    .arg(
        Arg::new("root")
            .long("root")
            .help("Bind MCP to one project directory")
            .value_parser(clap::value_parser!(std::path::PathBuf))
            .required(true),
    )
    .arg(
        Arg::new("access").long("access")
            .help("Maximum MCP privilege (default current). Admin permits uninstall and global cache cleanup")
            .value_parser(["current","write","admin"]),
    )
    .arg(
        Arg::new("bind")
            .long("bind")
            .help("HTTP loopback address and port (default 127.0.0.1:8765)")
            .value_parser(clap::value_parser!(std::net::SocketAddr))
            .requires("transport"),
    )
}

fn cache_commands() -> [Command; 3] {
    let list = Command::new("cache-list")
        .arg(options::flag("all","Include all registered projects"))
        .about("List cache sizes")
        .long_about("Read the current cache or the shared catalog with --all.")
        .after_long_help("Examples:\n  kodstar manage cache-list\n  kodstar manage cache-list --all --no-refresh");
    let clean = options::project(Command::new("cache-clean"),false)
        .about("Remove idle indexes")
        .long_about("Clean the current project's index or all idle indexes with --all. Registration and source files are preserved.")
        .after_long_help("Examples:\n  kodstar manage cache-clean\n  kodstar manage cache-clean --all")
        .arg(options::flag("all","Clean every inactive project"))
        .mut_arg("root",|a|a.conflicts_with("all"));
    let gc = Command::new("cache-gc")
        .about("Collect idle caches")
        .long_about(
            "Apply retention and size policies to registered idle caches. Preview with --dry-run.",
        )
        .after_long_help(
            "Examples:\n  kodstar manage cache-gc --dry-run\n  kodstar manage cache-gc",
        )
        .arg(options::flag("dry-run", "Preview eligible caches"));
    [
        project_read(list),
        options::format(clean),
        options::format(options::config(gc)),
    ]
}
