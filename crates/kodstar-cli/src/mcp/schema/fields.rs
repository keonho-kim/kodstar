// Purpose: 도구와 접근 권한별 입력 필드 및 사용 안내를 구성한다.
// Pattern: Protocol Schema.
// Usage: 도구 목록과 입력 검증이 같은 필드 목록을 사용한다.
// Related: crates/kodstar-cli/src/mcp/schema.rs, crates/kodstar-cli/src/mcp/schema/values.rs.

use super::{
    Access,
    values::{Field, Kind},
};

pub(super) fn for_tool(tool: &str, access: Access) -> Vec<Field> {
    use Kind::*;
    let mut fields = Vec::with_capacity(8);
    let mut add = |name, kind, description| {
        fields.push(Field {
            name,
            kind,
            description,
        })
    };
    if tool == "uninstall" {
        add(
            "confirm",
            Choice(&["remove_all_histories"]),
            "Requires explicit approval to remove all registered histories.",
        );
        return fields;
    }
    if matches!(tool, "init" | "branch" | "cache" | "history") && access >= Access::Write {
        add(
            "confirm",
            Flag,
            "Set true only after explicit approval for this operation.",
        );
    }
    if tool == "init" {
        add("full", Flag, "Reanalyze every file.");
        add(
            "verify",
            Flag,
            "Check file contents even when timestamps match.",
        );
        return fields;
    }
    if !matches!(tool, "watch" | "branch" | "cache") {
        add(
            "refresh",
            Choice(&["none", "metadata", "verify"]),
            "none uses the index, metadata checks changes, verify hashes contents.",
        );
    }
    if tool != "status" {
        add("limit", Number(1, 200), "Row cap. Default 50.");
    }
    if matches!(
        tool,
        "search" | "inspect" | "trace" | "impact" | "overview" | "history"
    ) {
        add(
            "all",
            Flag,
            "Replaces limit. Still capped at 200 rows / 1 MiB.",
        );
        if access >= Access::History && tool != "history" {
            add("revision", Text, "Checkpoint ID or label to read.");
        }
    }
    match tool {
        "watch" => add(
            "seconds",
            Number(1, 60),
            "Stop watching after this many seconds.",
        ),
        "branch" => {
            add(
                "action",
                Choice(&["list", "create", "switch", "delete"]),
                "Only list omits name.",
            );
            add("name", Text, "KodStar branch name. Avoid checkpoint IDs.");
        }
        "cache" => {
            let actions: &[_] = if access == Access::Admin {
                add("all", Flag, "Apply list or clean to all projects.");
                add(
                    "dry_run",
                    Flag,
                    "Preview gc without deleting caches. Otherwise gc requires confirmation.",
                );
                &["list", "clean", "gc"]
            } else {
                &["list", "clean"]
            };
            add(
                "action",
                Choice(actions),
                "Clean preserves checkpoint history.",
            );
        }
        "history" => {
            let actions: &[_] = match access {
                Access::Write | Access::Admin => {
                    add(
                        "name",
                        Text,
                        "Label for save. Use 1–128 ASCII letters, digits, dots, underscores or hyphens. Start with a letter or digit and avoid checkpoint IDs.",
                    );
                    add("revision", Text, "Checkpoint ID or label to restore.");
                    add(
                        "path",
                        Text,
                        "Limit restore to one project-relative path. Omitting it restores the whole checkpoint.",
                    );
                    &["list", "graph_diff", "diff", "save", "restore", "upgrade"]
                }
                Access::Source => &["list", "graph_diff", "diff"],
                _ => &["list", "graph_diff"],
            };
            add(
                "action",
                Choice(actions),
                "Only reads accept refresh (default metadata).",
            );
            add(
                "from",
                Text,
                "Earlier checkpoint for a comparison. Supply both endpoints or neither.",
            );
            add(
                "to",
                Text,
                "Later checkpoint. Omit refresh=verify for a fixed pair.",
            );
        }
        "search" => {
            add(
                "name",
                Text,
                "Symbol, prefix or ranked terms (up to 256 UTF-8 bytes for ranked).",
            );
            add(
                "mode",
                Choice(&["exact", "prefix", "ranked"]),
                "Default exact. ranked matches words in names and paths and includes direct relationships.",
            );
        }
        "trace" => {
            add("from", Text, "Start selector, e.g. src/api.rs::caller.");
            add("to", Text, "End selector, e.g. src/db.rs::save.");
        }
        "inspect" | "impact" => {
            add("file", Text, "Source path relative to the project root.");
            add(
                "at",
                Position,
                "1-based [line, UTF-8 byte column] of the named definition.",
            );
            if tool == "inspect" {
                add(
                    "kind",
                    Choice(&["symbols", "list", "refs", "deps", "related", "explain"]),
                    "symbols for definitions, list for file links, refs for users, deps for dependencies, related for both, explain for evidence.",
                );
                add(
                    "name",
                    Text,
                    "Symbol or qualified name. Omit for symbols and list.",
                );
                add("members", Flag, "Include members of the selected symbol.");
            } else {
                add("name", Text, "Narrow file impact to one symbol.");
                if access >= Access::History {
                    add(
                        "since",
                        Text,
                        "Changes since a checkpoint. Omit file, name, at and revision.",
                    );
                }
            }
        }
        _ => {}
    }
    if matches!(tool, "trace" | "inspect" | "impact") {
        add(
            "depth",
            Number(1, u64::MAX),
            "Hop limit. Omit with transitive=true.",
        );
        add("transitive", Flag, "Remove the hop limit.");
        add(
            "max_nodes",
            Number(0, u64::MAX),
            "Visit cap. 0 removes the cap.",
        );
        add("relations", Relations, "Edge types to follow.");
        add("sites", Flag, "Return individual uses.");
        add("include_candidates", Flag, "Include possible targets.");
        add("include_external", Flag, "Include external targets.");
        match tool {
            "trace" => add(
                "direction",
                Choice(&["in", "out", "both", "undirected"]),
                "out follows calls, undirected can reverse at each step.",
            ),
            "inspect" => add(
                "direction",
                Choice(&["in", "out", "both"]),
                "refs uses in, deps uses out. Omit for symbols.",
            ),
            _ => {}
        }
    }
    fields
}
