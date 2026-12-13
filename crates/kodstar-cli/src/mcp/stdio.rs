// Purpose: MCP 표준 입출력의 크기·신호·정체 및 종료를 관리한다.
// Pattern: Transport Adapter.
// Usage: MCP stdio 서버가 SDK와 취소 가능한 Unix I/O를 연결한다.
// Related: crates/kodstar-cli/src/mcp/mod.rs, crates/kodstar-cli/src/session/input.rs, crates/kodstar-cli/src/session/transport.rs.

use super::{INPUT_LIMIT, IO_TIMEOUT, Server, shutdown};
use crate::session::{
    input::{self, Read},
    transport::Writer,
};
use kodstar_core::{Cancellation, Error, Result};
use rmcp::{ServiceExt, transport::async_rw::AsyncRwTransport};
use std::{sync::atomic::AtomicBool, time::Instant};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream},
    runtime::Handle,
};

fn pump_input(mut stream: DuplexStream, cancel: Cancellation) -> Result<()> {
    let mut bytes = [0; 8192];
    let rt = Handle::current();
    while !cancel.is_cancelled() {
        match input::read(&mut bytes)? {
            Read::Eof => break,
            Read::Pending => continue,
            Read::Bytes(n) => {
                if let Err(e) = rt.block_on(stream.write_all(&bytes[..n])) {
                    if e.kind() == std::io::ErrorKind::BrokenPipe {
                        break;
                    }
                    return Err(Error::caused_by("feed MCP stdin", e));
                }
            }
        }
    }
    Ok(())
}

fn pump_output(mut stream: DuplexStream, cancel: Cancellation) -> Result<()> {
    let rt = Handle::current();
    let writer = Writer::new(std::io::stdout())?;
    let bounded = AtomicBool::new(true);
    let mut bytes = [0; 8192];
    loop {
        let n = rt
            .block_on(stream.read(&mut bytes))
            .map_err(|e| Error::caused_by("read MCP output", e))?;
        if n == 0 {
            return Ok(());
        }
        let mut deadline = Some(Instant::now() + IO_TIMEOUT);
        writer.send(&mut &bytes[..n], &cancel, &bounded, &mut deadline)?;
    }
}

pub(super) async fn serve(server: Server) -> Result<()> {
    let cancel = Cancellation::default();
    let (input, reader) = tokio::io::duplex(INPUT_LIMIT);
    let (writer, output) = tokio::io::duplex(INPUT_LIMIT);
    let read_cancel = cancel.clone();
    let write_cancel = cancel.clone();
    let input = tokio::task::spawn_blocking(move || pump_input(input, read_cancel));
    let mut output = tokio::task::spawn_blocking(move || pump_output(output, write_cancel));
    let transport = AsyncRwTransport::new_server(reader, writer).with_max_line_length(INPUT_LIMIT);
    let service = async move {
        let running = server
            .serve(transport)
            .await
            .map_err(|e| Error::caused_by("start MCP stdio", e))?;
        running
            .waiting()
            .await
            .map_err(|e| Error::caused_by("join MCP stdio", e))?;
        Ok(())
    };
    let mut writer_done = false;
    let outcome = tokio::select! {
        result = service => result,
        result = shutdown() => result,
        result = &mut output => {
            writer_done = true;
            result.map_err(|e| Error::caused_by("join MCP writer", e))?
        }
    };
    cancel.cancel();
    let read = input
        .await
        .map_err(|e| Error::caused_by("join MCP reader", e))?;
    if !writer_done {
        let write = output
            .await
            .map_err(|e| Error::caused_by("join MCP writer", e))?;
        if !matches!(&write,Err(e) if e.kind==kodstar_core::ErrorKind::Cancelled) {
            write?;
        }
    }
    outcome.and(read)
}
