// Exercise the same delivery path on all three operating systems without a model.
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{fs, process::Command, time::Duration};
use tokio::{
    net::TcpListener,
    time::{sleep, timeout},
};
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{
        Message,
        handshake::server::{Request, Response},
    },
};

#[tokio::test]
async fn local_worker_checks_identity_and_sends_authenticated_tool_output() {
    let home = tempfile::tempdir().unwrap();
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", server.local_addr().unwrap());
    let token = home.path().join("capability");
    fs::write(&token, "fixture-token\n").unwrap();
    let command = |session: &str| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cstm"));
        cmd.env("CSTM_HOME", home.path().join("state"))
            .env("CSTM_CODEX_WS", &url)
            .env("CSTM_CODEX_TOKEN_FILE", &token)
            .env_remove("CSTM_CODEX_SOCKET")
            .args(["--session", session, "--json-output"]);
        cmd
    };
    let run = |session: &str, args: &[&str]| -> Value {
        let out = command(session).args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let sender = "mock:sender";
    let target = "codex:abc";
    run(sender, &["create", "demo"]);
    run(sender, &["join", "demo", "--as", "sender"]);
    run(target, &["join", "demo", "--as", "target"]);
    run(sender, &["send", "target", "review this"]);
    let mut child = tokio::process::Command::from(command(target))
        .args(["daemon", "run"])
        .stdout(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    timeout(Duration::from_secs(10), async {
        let (socket, _) = server.accept().await.unwrap();
        let mut ws = accept_hdr_async(socket, check_auth).await.unwrap();
        let mut methods = Vec::new();
        while let Some(Ok(Message::Text(text))) = ws.next().await {
            let data: Value = serde_json::from_str(&text).unwrap();
            let method = data["method"].as_str().unwrap();
            methods.push(method.to_owned());
            let result = match method {
                "initialize" => json!({}),
                "initialized" => continue,
                "thread/read" => {
                    assert_eq!(data["params"]["threadId"], "abc");
                    json!({"thread":{"id":"abc","status":{"type":"idle"}}})
                }
                "turn/start" => {
                    let p = &data["params"];
                    assert_eq!(p["threadId"], "abc");
                    assert_eq!(p["input"], json!([]));
                    assert!(
                        p["toolOutput"]["output"]
                            .as_str()
                            .unwrap()
                            .contains("review this")
                    );
                    json!({"turn":{"id":"accepted"}})
                }
                _ => panic!("unexpected method: {method}"),
            };
            ws.send(Message::text(
                json!({"id":data["id"],"result":result}).to_string(),
            ))
            .await
            .unwrap();
            if method == "turn/start" {
                break;
            }
        }
        assert_eq!(
            methods,
            ["initialize", "initialized", "thread/read", "turn/start"]
        );
        while run(target, &["inbox"])[0]["state"] != "submitted" {
            sleep(Duration::from_millis(30)).await;
        }
        assert_eq!(run(target, &["daemon", "status"])["running"], true);
        assert_eq!(run(target, &["daemon", "stop"])["running"], false);
        assert!(child.wait().await.unwrap().success());
        assert_eq!(run(target, &["daemon", "status"])["running"], false);
    })
    .await
    .unwrap();
}

#[allow(clippy::result_large_err)]
fn check_auth(
    req: &Request,
    response: Response,
) -> Result<Response, tokio_tungstenite::tungstenite::handshake::server::ErrorResponse> {
    assert_eq!(req.headers()["authorization"], "Bearer fixture-token");
    Ok(response)
}
