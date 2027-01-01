// Purpose: MCP 프로젝트와 접근 권한을 바인딩하고 프로토콜 요청을 라우팅한다.
// Pattern: Protocol Adapter.
// Usage: CLI serve가 명시적으로 선택한 MCP 전송에서만 실행.
// Related: crates/kodstar-cli/src/mcp/execution.rs, crates/kodstar-cli/src/mcp/transport/mod.rs, crates/kodstar-cli/src/mcp/schema.rs.

mod execution;
mod host;
mod result;
mod schema;
mod tools;
mod transport;

use kodstar_core::{Error, Result};
use rmcp::{ErrorData, RoleServer, ServerHandler, model::*, service::RequestContext};
use schema::Access;
use std::{
    borrow::Cow, net::SocketAddr, path::PathBuf, process::ExitCode, sync::Arc, time::Duration,
};
use tokio::{sync::Semaphore, time::timeout};

const IO_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) struct Options {
    root: PathBuf,
    access: Access,
    bind: Option<SocketAddr>,
}
impl Options {
    pub(crate) fn parse(args: &clap::ArgMatches) -> Result<Self> {
        let root = args
            .get_one::<PathBuf>("root")
            .ok_or_else(|| Error::argument("MCP requires --root"))?
            .clone();
        let addr = args.get_one::<SocketAddr>("bind").copied();
        let bind = match args.get_one::<String>("transport").map(String::as_str) {
            None | Some("stdio") if addr.is_none() => None,
            Some("http") => {
                let addr = addr.unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 8765)));
                if !addr.ip().is_loopback() {
                    return Err(Error::argument("MCP HTTP requires a loopback address"));
                }
                Some(addr)
            }
            _ => {
                return Err(Error::argument(
                    "expected stdio or http; --bind requires http",
                ));
            }
        };
        let access = match args.get_one::<String>("access").map(String::as_str) {
            None | Some("current") => Access::Current,
            Some("write") => Access::Write,
            Some("admin") => Access::Admin,
            _ => return Err(Error::argument("invalid MCP access level")),
        };
        Ok(Self { root, bind, access })
    }
}

#[derive(Clone)]
struct Server {
    host: Arc<host::Host>,
    catalog: Arc<schema::Catalog>,
    queue: Arc<Semaphore>,
    workers: Arc<Semaphore>,
    updates: Arc<Semaphore>,
}

pub(crate) fn run(options: Options) -> Result<ExitCode> {
    let root = options
        .root
        .canonicalize()
        .map_err(|e| Error::caused_by("open MCP root", e))?;
    let server = Server {
        host: Arc::new(host::Host::open(root)?),
        catalog: Arc::new(schema::Catalog::new(options.access)),
        queue: Arc::new(Semaphore::new(16)),
        workers: Arc::new(Semaphore::new(4)),
        updates: Arc::new(Semaphore::new(2)),
    };
    transport::serve(server, options.bind)?;
    Ok(ExitCode::SUCCESS)
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("kodstar", kodstar_core::VERSION))
            .with_instructions(schema::instructions(self.catalog.access))
    }
    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Owned(vec![
            ProtocolVersion::V_2025_11_25,
            ProtocolVersion::V_2026_07_28,
        ])
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.catalog.list()))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, ErrorData> {
        let reply = timeout(Duration::from_secs(120), self.execute(request, ctx))
            .await
            .unwrap_or_else(|_| result::error("timeout", "MCP request deadline exceeded", true));
        Ok(CallToolResponse::Complete(reply))
    }
}
