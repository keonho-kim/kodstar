// Purpose: 한 세대의 에이전트 응답과 행·직렬화 예산, 로컬 경로 비공개를 소유한다.
// Pattern: Bounded Query Sink.
// Usage: CLI JSON과 MCP가 동일한 결과 객체를 소비한다.
// Related: crates/kodstar-cli/src/agent/row.rs, crates/kodstar-cli/src/run.rs, crates/kodstar-cli/src/mcp/host.rs.

mod row;

use kodstar_core::{
    CacheRequest, Command, Error, ErrorKind, Limit, Progress, Query, QueryMetadata, QueryRow,
    QuerySink, QuerySummary, Result,
};
use serde_json::{Value, json};

pub(crate) const DEFAULT_ROWS: usize = 10;
pub(crate) const MAX_ROWS: usize = 200;
pub(crate) const MAX_REPLY: usize = 1024 * 1024;
// Leave room for the JSON-RPC envelope and an escaped text mirror.
const BODY: usize = (MAX_REPLY - 8192) / 3;

#[derive(Clone, Copy, PartialEq)]
enum View {
    Overview,
    Unused,
    Links,
    Explanation,
    Report,
}

pub(crate) struct Sink<'a> {
    progress: &'a mut dyn FnMut(&Progress) -> Result<()>,
    view: View,
    metadata: Value,
    rows: Vec<Value>,
    limit: usize,
    remaining: usize,
    finish_cleanup: bool,
    stopped: Option<&'static str>,
    summary: Option<QuerySummary>,
}

// Count escaped JSON bytes before allocating an owned row, including for long paths.
pub(crate) struct Budget(pub usize);
impl std::io::Write for Budget {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or_else(|| std::io::Error::other("MCP byte limit"))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn public_metadata(value: &mut Value) {
    if let Some(object) = value.as_object_mut() {
        for key in [
            "root",
            "root_encoding",
            "cache",
            "cache_encoding",
            "maintenance",
        ] {
            object.remove(key);
        }
        if object.get("last_error").is_some_and(|v| !v.is_null()) {
            object.insert(
                "last_error".into(),
                json!("analysis failed; inspect local status"),
            );
        }
    }
}

impl<'a> Sink<'a> {
    pub(crate) fn new(
        command: &mut Command,
        limit: usize,
        progress: &'a mut dyn FnMut(&Progress) -> Result<()>,
    ) -> Self {
        let mut view = View::Report;
        let mut rows = limit;
        if let Command::Query(request) = command {
            view = match request.query {
                Query::Overview => View::Overview,
                Query::Unused => View::Unused,
                Query::Explain { .. } => View::Explanation,
                _ => View::Links,
            };
            rows = match request.options.limit {
                Limit::Default => DEFAULT_ROWS,
                Limit::Count(n) => n.get().min(MAX_ROWS),
                Limit::Unlimited => MAX_ROWS,
            };
            request.options.limit =
                Limit::Count(rows.try_into().expect("a positive bounded row count"));
        }
        Self {
            progress,
            view,
            metadata: Value::Null,
            rows: Vec::new(),
            limit: rows,
            remaining: BODY,
            finish_cleanup: matches!(
                command,
                Command::Cache {
                    request: CacheRequest::Clean { .. } | CacheRequest::Gc { dry_run: false },
                    ..
                }
            ),
            stopped: None,
            summary: None,
        }
    }
    pub(crate) fn watch_result(mut self) -> Result<Value> {
        let Some(mut summary) = self.summary.take() else {
            return Err(Error::new(
                ErrorKind::Cancelled,
                "watch ended before the initial scan",
            ));
        };
        summary.reasons.retain(|reason| *reason != "cancelled");
        summary.complete = summary.reasons.is_empty() && !summary.truncated;
        self.result(Ok(summary))
    }

    pub(crate) fn result(self, outcome: Result<QuerySummary>) -> Result<Value> {
        let summary = match outcome {
            Ok(mut summary) => {
                if let Some(reason) = self.stopped {
                    summary.truncated = true;
                    summary.complete = false;
                    summary.result_count = self.rows.len() as u64;
                    summary.reasons.push(reason);
                }
                json!(summary)
            }
            Err(e)
                if self.stopped.is_some_and(|reason| {
                    e.kind == ErrorKind::Limit && e.to_string() == reason
                }) =>
            {
                let mut summary=self.summary.map(|v|json!(v)).unwrap_or_else(||json!({
                    "visited_count":null,"unresolved_count":self.metadata["unresolved_count"],"reasons":[]
                }));
                summary["complete"] = json!(false);
                summary["truncated"] = json!(true);
                summary["result_count"] = json!(self.rows.len());
                if let Some(reasons) = summary["reasons"].as_array_mut() {
                    reasons.retain(|r| r != "resource_limit");
                    reasons.push(json!(self.stopped));
                }
                summary
            }
            Err(e) => return Err(e),
        };
        let Value::Object(mut body) = self.metadata else {
            return Err(Error::new(
                ErrorKind::Operation,
                "missing response metadata",
            ));
        };
        let Value::Object(fields) = summary else {
            return Err(Error::new(ErrorKind::Operation, "missing response summary"));
        };
        body.extend(fields);
        body.remove("unresolved_count");
        if self.view != View::Unused && body["truncated"] == false {
            body.remove("visited_count");
        }
        if body
            .get("coverage")
            .and_then(Value::as_object)
            .is_some_and(|c| c.is_empty())
        {
            body.remove("coverage");
        }
        body.insert("results".to_owned(), Value::Array(self.rows));
        Ok(Value::Object(body))
    }
}
impl QuerySink for Sink<'_> {
    fn begin(&mut self, metadata: &QueryMetadata) -> Result<()> {
        self.metadata = json!(metadata);
        public_metadata(&mut self.metadata);
        if self.view != View::Report
            && let Some(meta) = self.metadata.as_object_mut()
        {
            meta.retain(|k, _| {
                matches!(
                    k.as_str(),
                    "schema_version" | "generation" | "freshness" | "coverage"
                )
            });
            if let Some(coverage) = meta.get_mut("coverage").and_then(Value::as_object_mut) {
                coverage.retain(|k, v| {
                    self.view == View::Overview
                        && matches!(k.as_str(), "analyzed_files" | "symbols" | "relationships")
                        || matches!(
                            k.as_str(),
                            "failed_files"
                                | "partial_files"
                                | "fragment_files"
                                | "configuration_incomplete_files"
                                | "modeled_macro_files"
                                | "skipped_files"
                        ) && v.as_u64() != Some(0)
                });
            }
        }
        let mut budget = Budget(self.remaining);
        serde_json::to_writer(&mut budget, &self.metadata)
            .map_err(|_| Error::new(ErrorKind::Limit, "metadata exceeds agent response budget"))?;
        self.remaining = budget.0;
        Ok(())
    }
    fn row(&mut self, row: &QueryRow) -> Result<()> {
        let mut budget = Budget(self.remaining);
        let projected = row::Row {
            row,
            explain: self.view == View::Explanation,
        };
        let stop = if self.rows.len() >= self.limit {
            Some("result_limit")
        } else {
            match serde_json::to_writer(&mut budget, &projected) {
                Ok(()) => None,
                Err(e) if e.is_io() => Some("response_byte_limit"),
                Err(e) => return Err(Error::caused_by("encode tool row", e)),
            }
        };
        if let Some(reason) = stop {
            self.stopped = Some(reason);
            // Cleanup must drain the operation even when no more rows fit.
            if self.finish_cleanup {
                return Ok(());
            }
            return Err(Error::new(ErrorKind::Limit, reason));
        }
        self.remaining = budget.0.saturating_sub(1);
        let mut value =
            serde_json::to_value(&projected).map_err(|e| Error::caused_by("encode tool row", e))?;
        if let QueryRow::Diagnostic(diagnostic) = row {
            // Error details can contain untrusted source excerpts and absolute
            // paths. Preserve the actionable location without echoing them.
            let guidance = match diagnostic.code.as_str() {
                "source_syntax_partial" => diagnostic
                    .recovery_guidance()
                    .unwrap_or("Check the reported source line. Recovered links may be uncertain."),
                "native_macro_model" => {
                    "Use inspect with view=explain to check macro_effect and check the target resolution."
                }
                "unexpanded_native_macros" => {
                    "Inspect the invocation, the include order and conditional definitions."
                }
                "source_external_macro" => {
                    "The macro definition is outside the index. Check the included header before relying on argument or pointer flow."
                }
                "external_configuration" => {
                    "A referenced configuration is missing. Check the extends or project reference and its local package entry."
                }
                "configuration_incomplete" => {
                    "Check referenced configurations in this project's indexed inputs."
                }
                _ => "For details run kodstar manage doctor --format text locally.",
            };
            value["message"] = json!(guidance);
        }
        if let QueryRow::Cache(entry) = row {
            value["cache_id"] = json!(blake3::hash(entry.cache.as_bytes()).to_hex().to_string());
        }
        if matches!(
            row,
            QueryRow::Status(_) | QueryRow::Cache(_) | QueryRow::Init(_)
        ) {
            public_metadata(&mut value);
            if let Some(row) = value.as_object_mut() {
                row.remove("coverage");
                row.remove("generation");
                row.remove("indexed_at");
            }
        }
        self.rows.push(value);
        Ok(())
    }
    fn progress(&mut self, progress: &Progress) -> Result<()> {
        (self.progress)(progress)
    }
    fn finish(&mut self, summary: &QuerySummary) -> Result<()> {
        self.summary = Some(summary.clone());
        Ok(())
    }
}

pub(crate) fn failure(e: &Error) -> Value {
    let error = |code: &str, message: &str, retryable: bool| json!({"code":code,"message":message,"retryable":retryable});
    let detail = e.to_string();
    match e.kind {
        ErrorKind::Argument => error(
            "invalid_arguments",
            "Check the selector, options and project-relative path.",
            false,
        ),
        ErrorKind::Cancelled => error("cancelled", "request cancelled", false),
        ErrorKind::Limit => error(
            "resource_limit",
            "Narrow the search or reduce depth and limit. Check analysis coverage if the file is unavailable.",
            false,
        ),
        ErrorKind::NotFound if detail.contains("kodstar init") => error(
            "not_initialized",
            "Run kodstar init in the project root, then retry.",
            false,
        ),
        ErrorKind::NotFound => error(
            "not_found",
            "Check file and name with find or inspect. Use at to select an overload.",
            false,
        ),
        ErrorKind::Operation
            if detail.starts_with("lock timeout") && detail.contains("writer.lock") =>
        {
            error(
                "busy",
                "Project writer.lock timeout. Retry the read after the current writer finishes.",
                true,
            )
        }
        ErrorKind::Operation
            if detail.starts_with("lock timeout") || detail.starts_with("SQLite contention") =>
        {
            error(
                "busy",
                "Storage is busy. Back off before retrying reads. Check state before retrying writes.",
                true,
            )
        }
        ErrorKind::Operation if detail.contains("evidence index update") => error(
            "index_update_required",
            "Run kodstar init in the project root before reading this index.",
            false,
        ),
        ErrorKind::Operation => error(
            "operation_failed",
            "Check the project settings and run kodstar manage doctor locally. Verify the last generation before retrying a write.",
            false,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kodstar_core::OverviewRow;

    #[test]
    fn escaped_paths_obey_the_byte_limit_without_losing_prior_rows() -> Result<()> {
        let module = |path| {
            QueryRow::Overview(Box::new(OverviewRow::Module {
                path,
                path_encoding: None,
                files: 1,
            }))
        };
        let mut progress = |_: &Progress| Ok(());
        let mut sink = Sink::new(
            &mut Command::Languages {
                refresh: kodstar_core::Refresh::None,
            },
            2,
            &mut progress,
        );
        sink.begin(&QueryMetadata {
            schema_version: 5,
            relation_registry_version: kodstar_core::RELATION_REGISTRY_VERSION,
            engine_version: kodstar_core::VERSION,
            root: None,
            root_encoding: None,
            maintenance: None,
            generation: Some(1),
            indexed_at: None,
            freshness: "not_checked",
            coverage: Default::default(),
            unresolved_count: 0,
        })?;
        sink.row(&module("kept".into()))?;
        let error = sink.row(&module("\0".repeat(60_000))).unwrap_err();
        let body = sink.result(Err(error))?;
        assert!(serde_json::to_vec(&body).unwrap().len() < MAX_REPLY);
        assert_eq!(body["results"][0]["path"], "kept");
        assert_eq!(body["result_count"], 1);
        assert_eq!(body["complete"], false);
        assert_eq!(body["truncated"], true);
        assert_eq!(body["reasons"], json!(["response_byte_limit"]));
        Ok(())
    }
}
