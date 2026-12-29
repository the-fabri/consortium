//! Loopback only. Remote access goes through an operator-managed SSH
//! tunnel or HTTPS reverse proxy. Secrets never travel in URLs.
use super::{host, observe};
use crate::{actions, mcp, store};
use anyhow::{Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::post,
    serve::Listener,
};
use hyper::server::conn::http1;
use hyper_util::{rt::TokioIo, service::TowerToHyperService};
use rusqlite::TransactionBehavior;
use serde_json::{Value, json};
use std::{io::Write, net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::watch,
    time::timeout,
};

const DRAIN_TIMEOUT: Duration = Duration::from_secs(3);

enum Api {
    Link,
    Manual,
    Mcp,
    Observe(watch::Receiver<bool>),
    Participate,
}

async fn guard(req: Request, next: Next) -> Response {
    // No browser origins are authorized. In particular, a website cannot
    // enlist a browser to submit requests to the local listener.
    if req.headers().contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut result = next.run(req).await;
    result
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    result
}

async fn handle(api: Api, headers: HeaderMap, Json(req): Json<Value>) -> Response {
    let Some(key) = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
    else {
        return unauthorized();
    };
    if matches!(api, Api::Mcp) {
        if headers
            .get("mcp-protocol-version")
            .is_some_and(|v| !v.to_str().is_ok_and(|s| mcp::Transport::Http.supports(s)))
        {
            return StatusCode::BAD_REQUEST.into_response();
        }
        if req["jsonrpc"] != "2.0" || !req["method"].is_string() {
            return StatusCode::BAD_REQUEST.into_response();
        }
    }
    let key = key.to_owned();
    match tokio::task::spawn_blocking(move || process(api, &key, &req)).await {
        Ok(Ok(response)) => response,
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Bearer")],
    )
        .into_response()
}

fn process(api: Api, key: &str, req: &Value) -> Result<Response> {
    let mut db = store::open()?;
    let tx = if matches!(api, Api::Observe(_)) && req["action"] != "stream" {
        db.transaction()?
    } else {
        db.transaction_with_behavior(TransactionBehavior::Immediate)?
    };
    let Some(grant) = host::authenticate(&tx, key)? else {
        return Ok(unauthorized());
    };
    match (&api, grant.kind.as_str()) {
        (Api::Link, "machine" | "invite") | (Api::Manual | Api::Mcp, "manual") => (),
        (Api::Observe(_), _) if grant.can_observe() => (),
        (Api::Participate, _) if grant.can_participate() => (),
        _ => return Ok(unauthorized()),
    }
    let result = match api {
        Api::Observe(stop) => {
            let result = observe::request(&tx, grant, req, stop);
            return finish(tx, result);
        }
        Api::Participate => grant.participate(&tx, req),
        Api::Link => grant.machine(&tx, req),
        Api::Manual => actions::parse(req, actions::Access::Manual)
            .and_then(|cmd| grant.manual(&tx, cmd))
            .map(|mut v| actions::legacy_members(req, &mut v).unwrap_or(v)),
        Api::Mcp => {
            let Some(response) = grant.mcp(tx, req, mcp::Transport::Http) else {
                return Ok(StatusCode::ACCEPTED.into_response());
            };
            return Ok(Json(response).into_response());
        }
    };
    finish(tx, result.map(Json))
}

fn finish(tx: rusqlite::Transaction<'_>, result: Result<impl IntoResponse>) -> Result<Response> {
    Ok(match result {
        Ok(value) => {
            tx.commit()?;
            value.into_response()
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":e.to_string()})),
        )
            .into_response(),
    })
}

pub async fn serve(address: SocketAddr, json_output: bool) -> Result<()> {
    ensure!(
        address.ip().is_loopback(),
        "use a loopback address behind SSH or an HTTPS proxy"
    );
    store::open()?;
    let mut listener = tokio::net::TcpListener::bind(address).await?;
    let url = format!("http://{}", listener.local_addr()?);
    let (stop, shutdown) = watch::channel(false);
    let app = Router::new()
        .route("/v2/link", post(|h, r| handle(Api::Link, h, r)))
        .route("/v2/manual", post(|h, r| handle(Api::Manual, h, r)))
        .route("/mcp", post(|h, r| handle(Api::Mcp, h, r)))
        .route(
            "/v2/participate",
            post(|h, r| handle(Api::Participate, h, r)),
        )
        .route(
            "/v2/observe",
            post(move |h, r| handle(Api::Observe(shutdown.clone()), h, r)),
        )
        .layer(DefaultBodyLimit::max(512 * 1024))
        .layer(middleware::from_fn(guard));
    if json_output {
        println!("{}", json!({"listening":url}));
    } else {
        println!("Consortium sharing server listening on {url}");
    }
    std::io::stdout().flush()?;
    let mut interrupt = std::pin::pin!(tokio::signal::ctrl_c());
    let result = loop {
        tokio::select! {
            biased;
            result = &mut interrupt => break result,
            (socket, _) = Listener::accept(&mut listener) => {
                tokio::spawn(serve_connection(socket, app.clone(), stop.subscribe(), DRAIN_TIMEOUT));
            }
        }
    };
    drop(listener);
    drop(app);
    stop.send_replace(true);
    // Each connection and every stream cleanup holds a receiver, including
    // during a blocking DB operation. Only the network drain is time-limited.
    stop.closed().await;
    result?;
    Ok(())
}

// If a peer stops reading, HTTP may stop polling the SSE body altogether.
// Bound shutdown at the transport layer so dropping the connection also
// drops its stream and releases this server's observer lease.
async fn serve_connection(
    io: impl AsyncRead + AsyncWrite + Unpin,
    app: Router,
    mut stop: watch::Receiver<bool>,
    drain: Duration,
) {
    let mut connection = std::pin::pin!(
        http1::Builder::new().serve_connection(TokioIo::new(io), TowerToHyperService::new(app))
    );
    tokio::select! {
        _ = &mut connection => (),
        _ = stop.changed() => {
            connection.as_mut().graceful_shutdown();
            let _ = timeout(drain, &mut connection).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

    #[tokio::test]
    async fn shutdown_releases_a_blocked_stream_even_if_the_peer_stops_reading() {
        // A small in-memory transport gives deterministic backpressure without
        // depending on OS socket buffers or filling a real room with messages.
        let (mut peer, socket) = duplex(256);
        let (stop, receiver) = watch::channel(false);
        let app = Router::new().route("/", post(|| async { "x".repeat(8192) }));
        let task = tokio::spawn(serve_connection(
            socket,
            app,
            receiver,
            Duration::from_millis(30),
        ));
        peer.write_all(b"POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        let mut header = [0; 12];
        peer.read_exact(&mut header).await.unwrap();
        assert_eq!(&header, b"HTTP/1.1 200");
        stop.send_replace(true);
        timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        let mut tail = Vec::new();
        peer.read_to_end(&mut tail).await.unwrap();
        assert!(tail.len() < 8192);
    }
}
