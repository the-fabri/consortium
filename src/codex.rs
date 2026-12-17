use crate::store::{Job, Outcome};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{collections::HashSet, env, fs, path::PathBuf, time::Duration};
use tokio::{net::UnixStream, time::timeout};
use tokio_tungstenite::{WebSocketStream, client_async, tungstenite::Message};

type Socket = WebSocketStream<UnixStream>;

// Linux shared daemon. Never pick the first socket when its identity is ambiguous.
pub(crate) fn socket() -> Result<PathBuf> {
    if let Some(path) = env::var_os("CSTM_CODEX_SOCKET") {
        return Ok(path.into());
    }
    let dir = env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or(PathBuf::from(env::var_os("HOME").context("missing HOME")?).join(".codex"));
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
async fn rpc(ws: &mut Socket, id: u32, method: &str, params: Value) -> Result<Value> {
    ws.send(Message::text(
        json!({"id":id,"method":method,"params":params}).to_string(),
    ))
    .await?;
    while let Some(msg) = ws.next().await {
        if let Message::Text(data) = msg? {
            let v: Value = serde_json::from_str(&data)?;
            if v["id"] == id && v.get("method").is_none() {
                return Ok(v);
            }
        }
    }
    bail!("App Server disconnected")
}
async fn prepare(job: &Job) -> Result<Socket> {
    let (mut ws, _) =
        client_async("ws://localhost/", UnixStream::connect(socket()?).await?).await?;
    let init = rpc(
        &mut ws,
        1,
        "initialize",
        json!({"clientInfo":{"name":"cstm","version":env!("CARGO_PKG_VERSION")},"capabilities":{}}),
    )
    .await?;
    ensure!(init.get("result").is_some(), "initialize rejected");
    ws.send(Message::text(r#"{"method":"initialized"}"#))
        .await?;
    let read = rpc(&mut ws, 2, "thread/read", json!({"threadId":job.native})).await?;
    let thread = &read["result"]["thread"];
    ensure!(thread["id"] == job.native, "thread unavailable");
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

pub async fn deliver(job: &Job) -> Outcome {
    let limit = Duration::from_secs(10);
    let Ok(Ok(mut ws)) = timeout(limit, prepare(job)).await else {
        return Outcome::Retry;
    };
    match timeout(limit, rpc(&mut ws, 3, "turn/start", tool_output(job))).await {
        Ok(Ok(v)) if v.get("error").is_some() => Outcome::Retry,
        Ok(Ok(v)) if v["result"]["turn"]["id"].is_string() => Outcome::Submitted,
        _ => Outcome::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_data_is_always_standalone_tool_output() {
        let job = Job {
            id: 8,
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
