// Purpose: 도구별 매개변수와 사용 가능한 동작을 한 곳에서 선언한다.
// Pattern: Schema Table.
// Usage: MCP 카탈로그가 연결의 최대 권한에 맞춰 필드를 등록한다.
// Related: crates/kodstar-cli/src/mcp/schema.rs, crates/kodstar-cli/src/mcp/schema/values.rs.

use super::{
    Access,
    values::{Field, Kind::*},
};
use crate::{
    agent::MAX_ROWS,
    search::{ACTIONS, MODES, VIEWS},
};

const GRAPH: &[&str] = &["inspect", "impact", "trace"];
const QUERY: &[&str] = &["map", "find", "inspect", "impact", "trace", "unused"];

pub(super) fn search() -> Vec<Field> {
    vec![
        Field::new(
            "name",
            Text,
            &["find", "inspect", "impact"],
            "Identifier or keywords for find. Reuse the returned name for inspect or impact.",
        ),
        Field::new(
            "file",
            Text,
            &["inspect", "impact"],
            "Project-relative source path.",
        ),
        Field::new(
            "at",
            Position,
            &["inspect", "impact"],
            "Copy [line, byte column] from a result. Both start at 1.",
        ),
        Field::new(
            "mode",
            Choice(MODES),
            &["find"],
            "Defaults to ranked for multiple words, exact otherwise.",
        ),
        Field::new(
            "view",
            Choice(VIEWS),
            &["inspect"],
            "files lists connected files. explain includes symbol evidence. flow shows return, write and control dependencies for functions, or declared inputs for reactive state, schemas and CSS tokens.",
        ),
        Field::new("from", Text, &["trace"], "Start file::name."),
        Field::new("to", Text, &["trace"], "End file::name."),
        Field::new(
            "direction",
            Choice(&["in", "out", "both", "undirected"]),
            &["inspect", "trace"],
            "in for callers, out for dependencies. Only trace can switch directions with undirected.",
        ),
        Field::new(
            "depth",
            Number(1, u64::MAX),
            GRAPH,
            "Hop limit. Inspect defaults to one. Impact and trace include indirect links.",
        ),
        Field::new(
            "transitive",
            Flag,
            &["inspect"],
            "Follow indirect links. Omit depth.",
        ),
        Field::new(
            "evidence",
            Choice(kodstar_core::Evidence::VALUES),
            GRAPH,
            "standard includes inferences. strict keeps resolved links. all includes uncertain candidates.",
        ),
        Field::new(
            "relations",
            Relations,
            GRAPH,
            "Filter links, e.g. [\"calls\"].",
        ),
        Field::new("members", Flag, &["inspect"], "Include owned members."),
        Field::new("sites", Flag, GRAPH, "Separate individual uses."),
        Field::new("include_external", Flag, GRAPH, "Include external targets."),
        Field::new(
            "limit",
            Number(1, MAX_ROWS as u64),
            QUERY,
            "Maximum rows in the response.",
        ),
        Field::new(
            "max_nodes",
            Number(1, u64::MAX),
            QUERY,
            "Bound graph visits or scan work.",
        ),
        Field::new(
            "refresh",
            Choice(&["metadata", "verify", "none"]),
            ACTIONS,
            "Check saved edits (default), hash contents, or reuse a saved generation.",
        ),
    ]
}

pub(super) fn manage(access: Access) -> Vec<Field> {
    let mut fields = vec![
        Field::new(
            "confirm",
            if access == Access::Admin {
                Confirmation
            } else {
                Flag
            },
            &["init", "cache-clean", "cache-gc", "uninstall"],
            if access == Access::Admin {
                "Set true after approval. Uninstall requires remove_kodstar."
            } else {
                "Set true after approval."
            },
        ),
        Field::new("full", Flag, &["init"], "Force a full rebuild."),
        Field::new("verify", Flag, &["init"], "Hash files before updating."),
        Field::new(
            "seconds",
            Number(1, 60),
            &["watch"],
            "Required observation window.",
        ),
        Field::new(
            "refresh",
            Choice(&["metadata", "verify", "none"]),
            &["doctor", "languages", "cache-list"],
            "Use none for cached data.",
        ),
    ];
    if access == Access::Admin {
        fields.push(Field::new(
            "all",
            Flag,
            &["cache-list", "cache-clean"],
            "Apply to all projects.",
        ));
        fields.push(Field::new(
            "dry_run",
            Flag,
            &["cache-gc"],
            "Preview global cleanup without deleting data.",
        ));
    }
    fields
}
