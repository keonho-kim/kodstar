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
    progress: watch::Sender<&'static str>,
    metadata: Value,
    rows: Vec<Value>,
    limit: usize,
    remaining: usize,
    pub(super) finish_cleanup: bool,
    stopped: Option<&'static str>,
    summary: Option<QuerySummary>,
}

struct Bounded(Vec<u8>, usize);
impl std::io::Write for Bounded {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.1 - self.0.len() {
            return Err(std::io::Error::other("MCP byte limit"));
        }
        self.0.extend_from_slice(bytes);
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
        for key in ["analysis_error", "last_error"] {
            if object.get(key).is_some_and(|v| !v.is_null()) {
                object.insert(key.into(), json!("analysis failed; inspect local status"));
            }
        }
        if let Some(history) = object.get_mut("history") {
            public_metadata(history);
        }
    }
}

impl Sink {
    pub(super) fn new(limit: usize, progress: watch::Sender<&'static str>) -> Self {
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
        let result = CallToolResult::structured(
            json!({"metadata":self.metadata,"results":self.rows,"summary":summary}),
        );
        if serde_json::to_writer(Bounded(Vec::new(), MAX_REPLY - 4096), &result).is_err() {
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
            "Check status and the requested revision. Use search or inspect with kind=symbols to get a qualified name or definition position for at.",
            false,
        ),
        ErrorKind::Operation if detail.starts_with("recovery_required") => {
            error("recovery_required", "finish checkout locally", false)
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
        self.remaining = self
            .remaining
            .checked_sub(self.metadata.to_string().len())
            .ok_or_else(|| Error::new(ErrorKind::Limit, "metadata exceeds MCP budget"))?;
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
        let mut bytes = Bounded(Vec::new(), self.remaining);
        if let Err(e) = serde_json::to_writer(&mut bytes, row) {
            if e.is_io() {
                if self.finish_cleanup {
                    self.stopped = Some("response_byte_limit");
                    return Ok(());
                }
                return Err(self.stop("response_byte_limit"));
            }
            return Err(Error::caused_by("encode tool row", e));
        }
        self.remaining = self.remaining.saturating_sub(bytes.0.len() + 1);
        let mut value: Value =
            serde_json::from_slice(&bytes.0).map_err(|e| Error::caused_by("read tool row", e))?;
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
        self.progress.send_replace(progress.phase);
        Ok(())
    }
    fn finish(&mut self, summary: &QuerySummary) -> Result<()> {
        self.summary = Some(summary.clone());
        Ok(())
    }
}
