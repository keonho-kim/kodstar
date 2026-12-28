// Purpose: MCP 런타임 및 전송 방식 선택과 종료 신호의 수명을 관리한다.
// Pattern: Transport Adapter.
// Usage: mcp가 접근 권한을 확정한 서버와 선택한 바인딩을 전달한다.
// Related: crates/kodstar-cli/src/mcp/mod.rs, crates/kodstar-cli/src/mcp/transport/http.rs, crates/kodstar-cli/src/mcp/transport/stdio.rs.

mod http;
mod stdio;

use super::{Access, IO_TIMEOUT, Server};
use kodstar_core::{Error, Result};
use std::net::SocketAddr;

const INPUT_LIMIT: usize = 65536;

pub(super) fn serve(server: Server, bind: Option<SocketAddr>) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(12)
        .enable_all()
        .build()
        .map_err(|e| Error::caused_by("start MCP runtime", e))?;
    runtime.block_on(async {
        match bind {
            Some(addr) => http::serve(server, addr).await,
            None => stdio::serve(server).await,
        }
    })
}

async fn shutdown() -> Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term =
        signal(SignalKind::terminate()).map_err(|e| Error::caused_by("install SIGTERM", e))?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result.map_err(|e| Error::caused_by("listen for interrupt", e)),
        _ = term.recv() => Ok(())
    }
}
