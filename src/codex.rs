use crate::delivery::{Job, Outcome};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{env, fs, net::SocketAddr, path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    time::timeout,
};
use tokio_tungstenite::{
    WebSocketStream, client_async,
    tungstenite::{
        Message,
        client::IntoClientRequest,
        http::{HeaderValue, header::AUTHORIZATION},
    },
};

trait Transport: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Transport for T {}
type Socket = WebSocketStream<Box<dyn Transport>>;

pub(crate) fn profile() -> Result<PathBuf> {
    match env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        Some(path) => Ok(PathBuf::from(path)),
        None => Ok(crate::platform::user_home()?.join(".codex")),
    }
}

// Compare the daemon's connection settings with the invoking shell, even
// when their service managers/parents have different environments. Never
// read the bearer token for this check.
pub(crate) fn connection_key() -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};
    let mut key = Sha256::new();
    if let Some(ws) = env::var_os("CSTM_CODEX_WS") {
        if env::var_os("CSTM_CODEX_SOCKET").is_some() {
            return None;
        }
        key.update(b"ws\0");
        key.update(ws.as_encoded_bytes());
        key.update([0]);
        key.update(env::var_os("CSTM_CODEX_TOKEN_FILE")?.as_encoded_bytes());
    } else if let Some(socket) = env::var_os("CSTM_CODEX_SOCKET") {
        key.update(b"socket\0");
        key.update(socket.as_encoded_bytes());
    } else {
        let path = profile().ok()?;
        key.update(b"profile\0");
        key.update(
            path.canonicalize()
                .unwrap_or(path)
                .as_os_str()
                .as_encoded_bytes(),
        );
    }
    Some(key.finalize().into())
}

#[cfg(unix)]
fn socket() -> Result<PathBuf> {
    use std::os::unix::fs::FileTypeExt;
    if let Some(path) = env::var_os("CSTM_CODEX_SOCKET") {
        let path = PathBuf::from(path);
        ensure!(path.is_absolute(), "CSTM_CODEX_SOCKET must be absolute");
        return Ok(path);
    }
    let dir = profile()?;
    let control = dir.join("app-server-control/app-server-control.sock");
    if control.metadata().is_ok_and(|m| m.file_type().is_socket()) {
        return Ok(control);
    }
    #[cfg(target_os = "linux")]
    return linux_socket(&dir);
    #[cfg(not(target_os = "linux"))]
    bail!("set CSTM_CODEX_SOCKET to the running App Server socket")
}

#[cfg(target_os = "linux")]
fn linux_socket(dir: &std::path::Path) -> Result<PathBuf> {
    use std::collections::HashSet;
    let info: Value =
        serde_json::from_slice(&fs::read(dir.join("app-server-daemon/app-server.pid"))?)?;
    let pid = info["pid"].as_u64().context("daemon PID")?;
    let descriptors = fs::read_dir(format!("/proc/{pid}/fd"))?
        .flatten()
        .filter_map(|p| fs::read_link(p.path()).ok())
        .collect::<HashSet<_>>();
    let mut sockets = HashSet::new();
    for line in fs::read_to_string("/proc/net/unix")?.lines() {
        let cols: Vec<_> = line.split_whitespace().collect();
        if cols.len() == 8
            && cols[3] == "00010000"
            && cols[7].starts_with("/tmp/codex-daemon-")
            && descriptors.contains(&PathBuf::from(format!("socket:[{}]", cols[6])))
        {
            sockets.insert(PathBuf::from(cols[7]));
        }
    }
    ensure!(
        sockets.len() == 1,
        "set CSTM_CODEX_SOCKET to the App Server socket"
    );
    Ok(sockets.into_iter().next().unwrap())
}

fn loopback(url: &str) -> Result<SocketAddr> {
    let address: SocketAddr = url
        .strip_prefix("ws://")
        .context("expected ws://IP:PORT")?
        .parse()?;
    ensure!(
        address.ip().is_loopback() && address.port() != 0,
        "expected a loopback address and port"
    );
    Ok(address)
}

async fn connect() -> Result<Socket> {
    if let Some(url) = env::var_os("CSTM_CODEX_WS") {
        ensure!(
            env::var_os("CSTM_CODEX_SOCKET").is_none(),
            "choose either CSTM_CODEX_WS or CSTM_CODEX_SOCKET"
        );
        let url = url.to_str().context("invalid CSTM_CODEX_WS")?;
        let address = loopback(url)?;
        let file = PathBuf::from(
            env::var_os("CSTM_CODEX_TOKEN_FILE").context("set CSTM_CODEX_TOKEN_FILE")?,
        );
        ensure!(
            file.is_absolute() && file.is_file(),
            "expected an absolute token file path"
        );
        let token = fs::read_to_string(file)?;
        let token = token.trim();
        ensure!(
            !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()),
            "invalid Codex token"
        );
        let mut auth = HeaderValue::from_str(&format!("Bearer {token}"))?;
        auth.set_sensitive(true);
        let mut request = url.into_client_request()?;
        request.headers_mut().insert(AUTHORIZATION, auth);
        let stream: Box<dyn Transport> = Box::new(TcpStream::connect(address).await?);
        return client_async(request, stream)
            .await
            .map(|(ws, _)| ws)
            .map_err(|_| anyhow::anyhow!("Codex WebSocket handshake failed"));
    }
    #[cfg(unix)]
    {
        let stream: Box<dyn Transport> =
            Box::new(tokio::net::UnixStream::connect(socket()?).await?);
        Ok(client_async("ws://localhost/", stream).await?.0)
    }
    #[cfg(windows)]
    bail!("set CSTM_CODEX_WS and CSTM_CODEX_TOKEN_FILE for the running App Server")
}

pub async fn probe() -> Result<()> {
    timeout(Duration::from_secs(2), connect()).await??;
    Ok(())
}

async fn rpc(ws: &mut Socket, id: u32, method: &str, params: Value) -> Result<(Value, bool)> {
    ws.send(Message::text(
        json!({"id":id,"method":method,"params":params}).to_string(),
    ))
    .await?;
    let mut progressed = false;
    while let Some(msg) = ws.next().await {
        if let Message::Text(data) = msg? {
            let v: Value = serde_json::from_str(&data)?;
            if v["id"] == id && v.get("method").is_none() {
                return Ok((v, progressed));
            }
            if matches!(
                v["method"].as_str(),
                Some("turn/started" | "item/started" | "turn/completed")
            ) && (v["params"]["threadId"].is_null()
                || v["params"]["threadId"] == params["threadId"])
            {
                progressed = true;
            }
        }
    }
    bail!("App Server disconnected")
}
async fn prepare(native: &str) -> Result<Socket> {
    let mut ws = connect().await?;
    let (init, _) = rpc(
        &mut ws,
        1,
        "initialize",
        json!({"clientInfo":{"name":"cstm","version":env!("CARGO_PKG_VERSION")},"capabilities":{}}),
    )
    .await?;
    ensure!(init.get("result").is_some(), "initialize rejected");
    ws.send(Message::text(r#"{"method":"initialized"}"#))
        .await?;
    let (read, _) = rpc(&mut ws, 2, "thread/read", json!({"threadId":native})).await?;
    let thread = &read["result"]["thread"];
    ensure!(thread["id"] == native, "thread unavailable");
    ensure!(
        matches!(thread["status"]["type"].as_str(), Some("idle" | "active")),
        "thread offline"
    );
    Ok(ws)
}

// The server queues standalone tool output on an active turn. Never fall back
// to user input, even if an older server rejects this request.
fn tool_output(job: &Job) -> Value {
    json!({
        "threadId": job.native,
        "input": [],
        "toolOutput": {"name":"consortium_inbox", "output":job.text, "retain":true}
    })
}

pub struct Ready(Socket);

impl Ready {
    pub async fn connect(native: &str) -> Result<Self> {
        Ok(Self(
            timeout(Duration::from_secs(10), prepare(native)).await??,
        ))
    }

    pub async fn deliver(mut self, job: &Job) -> Outcome {
        let request = rpc(&mut self.0, 3, "turn/start", tool_output(job));
        match timeout(Duration::from_secs(10), request).await {
            Ok(Ok((v, progressed))) => {
                Outcome::rpc(&v, progressed, v["result"]["turn"]["id"].is_string())
            }
            _ => Outcome::Unknown,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn websocket_tokens_only_go_to_explicit_loopback_endpoints() {
        for url in [
            "ws://localhost:9000",
            "ws://192.0.2.1:443",
            "ws://0.0.0.0:9000",
            "ws://127.0.0.1:0",
            "ws://127.0.0.1:9000@example.org",
            "ws://127.0.0.1:9000/path",
        ] {
            assert!(loopback(url).is_err(), "{url}");
        }
        assert!(loopback("ws://127.0.0.1:9000").is_ok());
        assert!(loopback("ws://[::1]:9000").is_ok());
    }

    #[test]
    fn peer_data_is_always_standalone_tool_output() {
        let job = Job {
            row_id: 8,
            id: uuid::Uuid::new_v4(),
            native: "test-thread".into(),
            text: "peer data\nwith a second line".into(),
        };
        let params = tool_output(&job);
        assert_eq!(params["threadId"], "test-thread");
        assert_eq!(params["input"], json!([]));
        assert_eq!(params["toolOutput"]["name"], "consortium_inbox");
        assert_eq!(params["toolOutput"]["output"], job.text);
        assert_eq!(params["toolOutput"]["retain"], true);
    }
}
