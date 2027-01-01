// Purpose: 명시적 JSONL 내보내기의 행 단위 이벤트와 완료 표시.
// Pattern: Output Adapter.
// Usage: CLI Renderer가 metadata·행·summary 순서로 호출.
// Related: crates/kodstar-cli/src/output.rs.

use serde::Serialize;
use std::io::{self, Write};

#[derive(Serialize)]
struct Event<'a, T> {
    #[serde(rename = "type")]
    event: &'static str,
    #[serde(flatten)]
    value: &'a T,
}

pub(super) fn event(
    writer: &mut impl Write,
    event: &'static str,
    value: &impl Serialize,
) -> io::Result<()> {
    serde_json::to_writer(&mut *writer, &Event { event, value }).map_err(io::Error::other)?;
    writer.write_all(b"\n")
}
