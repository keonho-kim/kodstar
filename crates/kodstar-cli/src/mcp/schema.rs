// Purpose: MCP 권한별 도구 목록과 허용 인자 스키마를 정의한다.
// Pattern: Protocol Schema.
// Usage: 서버 목록 응답과 도구 호출 파서가 동일한 권한 규칙을 사용한다.
// Related: crates/kodstar-cli/src/mcp/tools.rs, crates/kodstar-cli/src/mcp/http.rs.

use rmcp::model::{JsonObject, Tool};
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Access {
    Current,
    History,
    Source,
    Write,
    Admin,
}

impl Access {
    pub(super) fn allows(self, tool: &str) -> bool {
        let minimum = match tool {
            "uninstall" => Self::Admin,
            "branch" | "init" | "watch" | "cache" | "doctor" | "languages" => Self::Write,
            "history" => Self::History,
            _ => Self::Current,
        };
        self >= minimum && TOOLS.iter().any(|(name, _, _)| *name == tool)
    }
}

const TOOLS: [(&str, &str, &[&str]); 14] = [
    (
        "init",
        "Initialize or rebuild this project's index. Requires confirm=true.",
        &["confirm"],
    ),
    (
        "doctor",
        "Check project integrity and report diagnostics.",
        &[],
    ),
    ("languages", "List supported source languages.", &[]),
    (
        "watch",
        "Synchronize and monitor this project for 1 to 60 seconds.",
        &["seconds"],
    ),
    (
        "branch",
        "List or create project branches. Switch rewrites files. Switch and delete require confirm=true.",
        &["action"],
    ),
    (
        "cache",
        "List or clean this project's analysis cache. Admin allows all projects and GC. Deletion requires confirm=true.",
        &["action"],
    ),
    (
        "uninstall",
        "Remove KodStar, settings, caches and ALL registered histories. Original files remain. Ends this server's access.",
        &["confirm"],
    ),
    (
        "search",
        "Find definitions by name or ranked terms.",
        &["name"],
    ),
    (
        "inspect",
        "Look up symbols, file links, dependencies, references or evidence. Object queries require name.",
        &["kind", "file"],
    ),
    (
        "trace",
        "Find a path between two file::qualified-name selectors.",
        &["from", "to"],
    ),
    (
        "impact",
        "Find incoming impact candidates for file and optional name, or since a checkpoint.",
        &[],
    ),
    (
        "history",
        "List checkpoints or compare two saved states. Pass from and to together.",
        &["action"],
    ),
    (
        "overview",
        "Summarize project structure and dependency cycles.",
        &[],
    ),
    (
        "status",
        "Inspect the published generation and source freshness. Defaults to none.",
        &[],
    ),
];

pub(super) fn properties(tool: &str, access: Access) -> JsonObject {
    let mut fields = JsonObject::new();
    let text = json!({"type":"string","minLength":1});
    let flag = json!({"type":"boolean"});
    if tool == "uninstall" {
        fields.insert(
            "confirm".into(),
            json!({"type":"string","enum":["remove_all_histories"]}),
        );
        return fields;
    }
    if matches!(tool, "init" | "branch" | "cache" | "history") && access >= Access::Write {
        fields.insert("confirm".into(), flag.clone());
    }
    if tool == "init" {
        fields.insert("full".into(), flag.clone());
        fields.insert("verify".into(), flag);
        return fields;
    }
    if !matches!(tool, "watch" | "branch" | "cache") {
        fields.insert(
            "refresh".into(),
            json!({"type":"string","enum":["none","metadata","verify"]}),
        );
    }
    if tool != "status" {
        fields.insert(
            "limit".into(),
            json!({"type":"integer","minimum":1,"maximum":200}),
        );
    }
    if matches!(
        tool,
        "search" | "inspect" | "trace" | "impact" | "overview" | "history"
    ) {
        fields.insert("all".into(),json!({"type":"boolean","description":"Remove the engine row limit. MCP still caps output at 200 rows and 1 MiB."}));
    }
    if access >= Access::History
        && matches!(tool, "search" | "inspect" | "trace" | "impact" | "overview")
    {
        fields.insert("revision".into(), text.clone());
    }
    match tool {
        "watch" => {
            fields.insert(
                "seconds".into(),
                json!({"type":"integer","minimum":1,"maximum":60}),
            );
        }
        "branch" => {
            fields.insert(
                "action".into(),
                json!({"type":"string","enum":["list","create","switch","delete"]}),
            );
            fields.insert("name".into(), text.clone());
        }
        "cache" => {
            let mut actions = vec!["list", "clean"];
            if access == Access::Admin {
                actions.push("gc");
                fields.insert("all".into(), flag.clone());
                fields.insert("dry_run".into(), flag);
            }
            fields.insert("action".into(), json!({"type":"string","enum":actions}));
        }
        "search" => {
            fields.insert("name".into(), text.clone());
            fields.insert(
                "mode".into(),
                json!({"type":"string","enum":["exact","prefix","ranked"]}),
            );
        }
        "inspect" | "impact" => {
            for key in ["file", "name"] {
                fields.insert(key.into(), text.clone());
            }
            fields.insert("at".into(),json!({"type":"array","items":{"type":"integer","minimum":1},"minItems":2,"maxItems":2}));
            if tool == "inspect" {
                fields.insert("kind".into(),json!({"type":"string","enum":["symbols","list","refs","deps","related","explain"]}));
                fields.insert("members".into(), json!({"type":"boolean"}));
            } else if access != Access::Current {
                fields.insert("since".into(), text.clone());
            }
        }
        "trace" | "history" => {
            fields.insert("from".into(), text.clone());
            fields.insert("to".into(), text);
            if tool == "history" {
                let mut actions = vec!["list", "graph_diff"];
                if access >= Access::Source {
                    actions.push("diff");
                }
                if access >= Access::Write {
                    actions.extend(["save", "restore", "upgrade"]);
                    for key in ["name", "revision", "path"] {
                        fields.insert(key.into(), json!({"type":"string","minLength":1}));
                    }
                }
                fields.insert("action".into(), json!({"type":"string","enum":actions}));
            }
        }
        _ => {}
    }
    if matches!(tool, "trace" | "inspect" | "impact") {
        fields.insert("depth".into(), json!({"type":"integer","minimum":1}));
        fields.insert(
            "relations".into(),
            json!({"type":"array","items":{"type":"string"}}),
        );
        fields.insert("max_nodes".into(), json!({"type":"integer","minimum":0}));
        for key in [
            "sites",
            "include_candidates",
            "include_external",
            "transitive",
        ] {
            fields.insert(key.into(), json!({"type":"boolean"}));
        }
        if tool != "impact" {
            fields.insert(
                "direction".into(),
                json!({"type":"string","enum":["in","out","both","undirected"]}),
            );
        }
    }
    fields
}

pub(super) fn list(access: Access) -> Vec<Tool> {
    TOOLS
        .iter()
        .filter(|(name, _, _)| access.allows(name))
        .map(|(name, description, required)| {
            let schema = JsonObject::from_iter([
                ("type".into(), json!("object")),
                ("properties".into(), Value::Object(properties(name, access))),
                ("required".into(), json!(required)),
                ("additionalProperties".into(), json!(false)),
            ]);
            Tool::new(
                *name,
                if *name == "history" && access >= Access::Write {
                    format!("{description} Save with name. Restore rewrites files at revision and optional path. Restore and upgrade require confirm=true.")
                } else if matches!(*name,"branch"|"cache"|"uninstall") {
                    description.to_string()
                } else {
                    format!("{description} Refresh can capture source history and update indexes.")
                },
                schema,
            )
        })
        .collect()
}
