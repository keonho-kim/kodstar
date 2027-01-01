// Purpose: 루프백 MCP HTTP의 인증·요청 크기·연결 수와 종료 경계를 소유한다.
// Pattern: Transport Adapter.
// Usage: serve --transport http가 /mcp 엔드포인트를 시작한다.
// Related: crates/kodstar-cli/src/mcp/mod.rs, crates/kodstar-cli/src/mcp/tools.rs.

use super::{Access, INPUT_LIMIT, IO_TIMEOUT, Server, shutdown};
use http_body_util::{BodyExt, Full, Limited, combinators::BoxBody};
use hyper::{
    Request, Response,
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use kodstar_core::{Error, Result};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
};
use std::{
    convert::Infallible,
    io::{Read, Write},
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tempfile::NamedTempFile;
use tokio::{net::TcpListener, task::JoinSet, time::timeout};

type Reply = Response<BoxBody<Bytes, Infallible>>;
type Service = StreamableHttpService<Server, NeverSessionManager>;

struct Endpoint {
    digest: blake3::Hash,
    service: Service,
    window: Mutex<(Instant, usize)>,
}

impl Endpoint {
    fn admit(&self) -> bool {
        let mut state = self.window.lock().unwrap_or_else(|e| e.into_inner());
        if state.0.elapsed() >= Duration::from_secs(1) {
            *state = (Instant::now(), 0);
        }
        state.1 += 1;
        state.1 <= 128
    }
}

fn credentials(server: Server, addr: SocketAddr) -> Result<(NamedTempFile, Vec<Endpoint>)> {
    let mut file =
        NamedTempFile::new().map_err(|e| Error::caused_by("create MCP token file", e))?;
    let mut random =
        std::fs::File::open("/dev/urandom").map_err(|e| Error::caused_by("open OS entropy", e))?;
    let mut tokens = serde_json::Map::new();
    let mut endpoints = Vec::new();
    for (name, access) in [
        ("current", Access::Current),
        ("write", Access::Write),
        ("admin", Access::Admin),
    ] {
        if access > server.catalog.access {
            continue;
        }
        let mut bytes = [0u8; 32];
        random
            .read_exact(&mut bytes)
            .map_err(|e| Error::caused_by("generate MCP credential", e))?;
        let token = blake3::Hash::from_bytes(bytes).to_hex().to_string();
        let digest = blake3::hash(token.as_bytes());
        tokens.insert(name.into(), token.into());
        let mut scoped = server.clone();
        if access != server.catalog.access {
            scoped.catalog = Arc::new(crate::mcp::schema::Catalog::new(access));
        }
        let config = StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true)
            .with_max_request_body_bytes(INPUT_LIMIT)
            .with_allowed_hosts([addr.to_string(), format!("localhost:{}", addr.port())])
            .enforce_origin_validation();
        let service = StreamableHttpService::new(
            move || Ok(scoped.clone()),
            Arc::new(NeverSessionManager::default()),
            config,
        );
        endpoints.push(Endpoint {
            digest,
            service,
            window: Mutex::new((Instant::now(), 0)),
        });
    }
    serde_json::to_writer(&mut file, &tokens)
        .map_err(|e| Error::caused_by("write MCP credentials", e))?;
    file.flush()
        .map_err(|e| Error::caused_by("flush MCP credentials", e))?;
    Ok((file, endpoints))
}

fn reject(status: u16) -> Reply {
    Response::builder()
        .status(status)
        .body(Full::new(Bytes::new()).boxed())
        .expect("static HTTP status")
}

async fn handle(request: Request<Incoming>, endpoints: Arc<Vec<Endpoint>>) -> Reply {
    if request.uri().path() != "/mcp" || request.uri().query().is_some() {
        return reject(404);
    }
    let headers = request.headers();
    if headers.contains_key("origin") {
        return reject(403);
    }
    let Some(token) = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    else {
        return reject(401);
    };
    let digest = blake3::hash(token.as_bytes());
    let Some(endpoint) = endpoints.iter().find(|e| e.digest == digest) else {
        return reject(401);
    };
    if !endpoint.admit() {
        return reject(429);
    }
    let (mut parts, body) = request.into_parts();
    parts.headers.remove("authorization");
    let bytes = match timeout(IO_TIMEOUT, Limited::new(body, INPUT_LIMIT).collect()).await {
        Ok(Ok(data)) => data.to_bytes(),
        Ok(Err(_)) => return reject(413),
        Err(_) => return reject(408),
    };
    endpoint
        .service
        .handle(Request::from_parts(parts, Full::new(bytes)))
        .await
}

pub(super) async fn serve(server: Server, addr: SocketAddr) -> Result<()> {
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|e| Error::caused_by("bind MCP HTTP", e))?;
    let addr = listener
        .local_addr()
        .map_err(|e| Error::caused_by("get MCP address", e))?;
    let (tokens, endpoints) = credentials(server, addr)?;
    eprintln!(
        "kodstar MCP http://{addr}/mcp credentials {}",
        tokens.path().display()
    );
    let endpoints = Arc::new(endpoints);
    let mut connections = JoinSet::new();
    let stop = shutdown();
    tokio::pin!(stop);
    let outcome = loop {
        tokio::select! {
            biased;
            result = &mut stop => break result,
            Some(result) = connections.join_next(), if !connections.is_empty() => {
                if let Err(e) = result {
                    break Err(Error::caused_by("MCP connection task failed", e));
                }
            }
            accepted = listener.accept(), if connections.len() < 32 => {
                let (socket, _) = match accepted {
                    Ok(pair) => pair,
                    Err(e) => break Err(Error::caused_by("accept MCP connection", e)),
                };
                let endpoints = endpoints.clone();
                connections.spawn(async move {
                    serve_socket(socket, endpoints).await;
                });
            }
        }
    };
    connections.shutdown().await;
    tokens
        .close()
        .map_err(|e| Error::caused_by("remove MCP credentials", e))?;
    outcome
}

async fn serve_socket(socket: tokio::net::TcpStream, endpoints: Arc<Vec<Endpoint>>) {
    let handler = service_fn(move |request| {
        let endpoints = endpoints.clone();
        async move { Ok::<_, Infallible>(handle(request, endpoints).await) }
    });
    let connection = http1::Builder::new()
        .keep_alive(false)
        .timer(TokioTimer::new())
        .header_read_timeout(IO_TIMEOUT)
        .max_buf_size(INPUT_LIMIT)
        .serve_connection(TokioIo::new(socket), handler);
    match timeout(Duration::from_secs(130), connection).await {
        Ok(Ok(())) => (),
        Ok(Err(_)) => tracing::debug!("HTTP connection closed"),
        Err(_) => tracing::debug!("HTTP connection timed out"),
    }
}
