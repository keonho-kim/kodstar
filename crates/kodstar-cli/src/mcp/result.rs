// Purpose: 공통 응답에 MCP 전송 봉투와 공개 오류를 적용한다.
// Pattern: Protocol Adapter.
// Usage: MCP host가 에이전트 조회 결과와 실패를 전달한다.
// Related: crates/kodstar-cli/src/agent.rs, crates/kodstar-cli/src/mcp/host.rs.

use crate::agent::{Budget, MAX_REPLY};
use kodstar_core::{Error, Result};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};

pub(super) fn reply(outcome: Result<Value>) -> CallToolResult {
    let body = match outcome {
        Ok(body) => body,
        Err(err) => return failure(err),
    };
    let result = CallToolResult::structured(body);
    if serde_json::to_writer(Budget(MAX_REPLY - 4096), &result).is_err() {
        return error("response_limit", "narrow the query", false);
    }
    result
}
pub(super) fn error(code: &str, message: &str, retry: bool) -> CallToolResult {
    CallToolResult::structured_error(json!({"code":code,"message":message,"retryable":retry}))
}

pub(super) fn failure(e: Error) -> CallToolResult {
    CallToolResult::structured_error(crate::agent::failure(&e))
}
