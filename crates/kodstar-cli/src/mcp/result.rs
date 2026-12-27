// Purpose: MCP 도구 응답의 행·바이트 제한과 공개 가능한 메타데이터를 결정한다.
// Pattern: Query Sink.
// Usage: MCP 실행 worker가 엔진 결과를 수집한 후 구조화된 응답을 전달한다.
// Related: crates/kodstar-cli/src/mcp/mod.rs, crates/kodstar-core/src/domain/results.rs.

use kodstar_core::{
    Error, ErrorKind, Progress, QueryMetadata, QueryRow, QuerySink, QuerySummary, Result,
};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use tokio::sync::watch;

// Allow for the SDK's text mirror, JSON escaping and the final protocol envelope.
const MAX_REPLY: usize = 1024 * 1024;
const BODY: usize = (MAX_REPLY - 8192) / 3;

pub(super) struct Sink {
    progress: Option<watch::Sender<&'static str>>,
    metadata: Value,
    rows: Vec<Value>,
    limit: usize,
    remaining: usize,
    pub(super) finish_cleanup: bool,
    stopped: Option<&'static str>,
    summary: Option<QuerySummary>,
}

// Count escaped JSON bytes before allocating an owned row, including for long paths.
struct Budget(usize);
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

impl Sink {
    pub(super) fn new(limit: usize, progress: Option<watch::Sender<&'static str>>) -> Self {
        Self {
            progress,
            metadata: Value::Null,
            rows: Vec::new(),
            limit,
            remaining: BODY,
            stopped: None,
            finish_cleanup: false,
            summary: None,
        }
    }
    fn stop(&mut self, reason: &'static str) -> Error {
        self.stopped = Some(reason);
        Error::new(ErrorKind::Limit, reason)
    }

    pub(super) fn watch_result(mut self) -> CallToolResult {
        let Some(mut summary) = self.summary.take() else {
            return error("timeout", "watch ended before the initial scan", true);
        };
        summary.reasons.retain(|reason| *reason != "cancelled");
        summary.complete = summary.reasons.is_empty() && !summary.truncated;
        self.result(Ok(summary))
    }

    pub(super) fn result(self, outcome: Result<QuerySummary>) -> CallToolResult {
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
            Err(e) => return failure(e),
        };
        let body = serde_json::Map::from_iter([
            ("metadata".into(), self.metadata),
            ("results".into(), Value::Array(self.rows)),
            ("summary".into(), summary),
        ]);
        let result = CallToolResult::structured(Value::Object(body));
        if serde_json::to_writer(Budget(MAX_REPLY - 4096), &result).is_err() {
            return error("response_limit", "narrow the query", false);
        }
        result
    }
}

pub(super) fn error(code: &str, message: &str, retry: bool) -> CallToolResult {
    CallToolResult::structured_error(json!({"code":code,"message":message,"retryable":retry}))
}

pub(super) fn failure(e: Error) -> CallToolResult {
    let detail = e.to_string();
    match e.kind {
        ErrorKind::Argument => error(
            "invalid_arguments",
            "Check tools/list for allowed option combinations and project-relative paths.",
            false,
        ),
        ErrorKind::Cancelled => error("cancelled", "request cancelled", false),
        ErrorKind::Limit => error(
            "resource_limit",
            "Narrow the search or reduce depth and limit. Check analysis coverage if the file is unavailable.",
            false,
        ),
        ErrorKind::NotFound => error(
            "not_found",
            "Check status and the selected file. Use search or inspect with kind=symbols to get a qualified name or definition position for at.",
            false,
        ),
        ErrorKind::Operation
            if detail.starts_with("lock timeout") || detail.starts_with("SQLite contention") =>
        {
            error(
                "busy",
                "Storage is busy. Back off before retrying reads. Check state before retrying writes.",
                true,
            )
        }
        ErrorKind::Operation => error(
            "operation_failed",
            "inspect local KodStar diagnostics",
            false,
        ),
    }
}

impl QuerySink for Sink {
    fn begin(&mut self, metadata: &QueryMetadata) -> Result<()> {
        self.metadata = json!(metadata);
        public_metadata(&mut self.metadata);
        let mut budget = Budget(self.remaining);
        serde_json::to_writer(&mut budget, &self.metadata)
            .map_err(|_| Error::new(ErrorKind::Limit, "metadata exceeds MCP budget"))?;
        self.remaining = budget.0;
        Ok(())
    }
    fn row(&mut self, row: &QueryRow) -> Result<()> {
        if self.rows.len() >= self.limit {
            if self.finish_cleanup {
                self.stopped = Some("result_limit");
                return Ok(());
            }
            return Err(self.stop("result_limit"));
        }
        let mut budget = Budget(self.remaining);
        if let Err(e) = serde_json::to_writer(&mut budget, row) {
            if e.is_io() {
                if self.finish_cleanup {
                    self.stopped = Some("response_byte_limit");
                    return Ok(());
                }
                return Err(self.stop("response_byte_limit"));
            }
            return Err(Error::caused_by("encode tool row", e));
        }
        self.remaining = budget.0.saturating_sub(1);
        let mut value =
            serde_json::to_value(row).map_err(|e| Error::caused_by("encode tool row", e))?;
        if matches!(row, QueryRow::Diagnostic(_)) {
            value["message"] = json!("inspect local diagnostics for details");
        }
        if let QueryRow::Cache(entry) = row {
            value["cache_id"] = json!(blake3::hash(entry.cache.as_bytes()).to_hex().to_string());
        }
        if matches!(
            row,
            QueryRow::Status(_) | QueryRow::Cache(_) | QueryRow::Init(_)
        ) {
            public_metadata(&mut value);
        }
        self.rows.push(value);
        Ok(())
    }
    fn progress(&mut self, progress: &Progress) -> Result<()> {
        if let Some(sender) = &self.progress {
            sender.send_replace(progress.phase);
        }
        Ok(())
    }
    fn finish(&mut self, summary: &QuerySummary) -> Result<()> {
        self.summary = Some(summary.clone());
        Ok(())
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
        let mut sink = Sink::new(2, None);
        sink.row(&module("kept".into()))?;
        let error = sink.row(&module("\0".repeat(60_000))).unwrap_err();
        let reply = sink.result(Err(error));
        assert!(serde_json::to_vec(&reply).unwrap().len() < MAX_REPLY);
        let body = reply.structured_content.unwrap();
        assert_eq!(body["results"][0]["path"], "kept");
        assert_eq!(body["summary"]["result_count"], 1);
        assert_eq!(body["summary"]["complete"], false);
        assert_eq!(body["summary"]["truncated"], true);
        assert_eq!(body["summary"]["reasons"], json!(["response_byte_limit"]));
        Ok(())
    }
}
