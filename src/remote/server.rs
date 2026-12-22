//! Loopback only. Remote access goes through an operator-managed SSH
//! tunnel or HTTPS reverse proxy. Secrets never travel in URLs.
use super::host;
use crate::{actions, mcp, store};
use anyhow::{Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::post,
};
use rusqlite::TransactionBehavior;
use serde_json::{Value, json};
use std::{io::Write, net::SocketAddr};

#[derive(Clone, Copy)]
enum Api {
    Link,
    Manual,
    Mcp,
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
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(grant) = host::authenticate(&tx, key)? else {
        return Ok(unauthorized());
    };
    match (api, grant.kind.as_str()) {
        (Api::Link, "machine" | "invite") | (Api::Manual | Api::Mcp, "manual") => (),
        _ => return Ok(unauthorized()),
    }
    let result = match api {
        Api::Link => grant.machine(&tx, req),
        Api::Manual => {
            actions::parse(req, actions::Access::Manual).and_then(|cmd| grant.manual(&tx, cmd))
        }
        Api::Mcp => {
            let Some(response) = grant.mcp(tx, req, mcp::Transport::Http) else {
                return Ok(StatusCode::ACCEPTED.into_response());
            };
            return Ok(Json(response).into_response());
        }
    };
    Ok(match result {
        Ok(value) => {
            tx.commit()?;
            Json(value).into_response()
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
    let listener = tokio::net::TcpListener::bind(address).await?;
    let url = format!("http://{}", listener.local_addr()?);
    let app = Router::new()
        .route("/v1/link", post(|h, r| handle(Api::Link, h, r)))
        .route("/v1/manual", post(|h, r| handle(Api::Manual, h, r)))
        .route("/mcp", post(|h, r| handle(Api::Mcp, h, r)))
        .layer(DefaultBodyLimit::max(512 * 1024))
        .layer(middleware::from_fn(guard));
    if json_output {
        println!("{}", json!({"listening":url}));
    } else {
        println!("Consortium sharing server listening on {url}");
    }
    std::io::stdout().flush()?;
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
