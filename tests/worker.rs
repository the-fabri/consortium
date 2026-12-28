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
    deliver(Scenario::Accepted).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn managed_upgrade_finishes_the_in_flight_send_before_requesting_a_restart() {
    deliver(Scenario::Upgrade).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn explicit_stop_during_upgrade_waits_for_the_receipt_and_cancels_restart() {
    deliver(Scenario::StopDuringUpgrade).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn withdrawn_upgrade_keeps_the_worker_and_allows_a_later_replacement() {
    deliver(Scenario::WithdrawUpgrade).await;
}

#[tokio::test]
async fn stop_reports_an_error_if_the_last_receipt_cannot_be_saved() {
    deliver(Scenario::FailedDrain).await;
}

#[tokio::test]
async fn progress_before_an_error_prevents_another_turn() {
    deliver(Scenario::Error(-32603, true, "unknown")).await;
    deliver(Scenario::Error(-32602, true, "unknown")).await;
    deliver(Scenario::Error(-32602, false, "pending")).await;
}

#[tokio::test]
async fn leaving_during_thread_read_prevents_a_turn_in_the_next_consortium() {
    deliver(Scenario::Rejoin).await;
}

enum Scenario {
    Accepted,
    #[cfg(target_os = "linux")]
    Upgrade,
    #[cfg(target_os = "linux")]
    StopDuringUpgrade,
    #[cfg(target_os = "linux")]
    WithdrawUpgrade,
    FailedDrain,
    Error(i32, bool, &'static str),
    Rejoin,
}

async fn deliver(scenario: Scenario) {
    let home = tempfile::tempdir().unwrap();
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", server.local_addr().unwrap());
    let token = home.path().join("capability");
    fs::write(&token, "fixture-token\n").unwrap();
    let installed = home.path().join("cstm");
    let configure = |mut cmd: Command, session: &str| {
        cmd.env("CSTM_HOME", home.path().join("state"))
            .env("CSTM_CODEX_WS", &url)
            .env("CSTM_CODEX_TOKEN_FILE", &token)
            .env_remove("CSTM_CODEX_SOCKET")
            .args(["--session", session, "--json-output"]);
        cmd
    };
    let command = |session: &str| configure(Command::new(env!("CARGO_BIN_EXE_cstm")), session);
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
    let body = format!("review this {}hidden suffix", "가".repeat(120));
    run(sender, &["send", "target", &body]);
    #[cfg(target_os = "linux")]
    let (upgrade, stop_on_upgrade, withdraw) = (
        matches!(
            scenario,
            Scenario::Upgrade | Scenario::StopDuringUpgrade | Scenario::WithdrawUpgrade
        ),
        matches!(scenario, Scenario::StopDuringUpgrade),
        matches!(scenario, Scenario::WithdrawUpgrade),
    );
    #[cfg(not(target_os = "linux"))]
    let (upgrade, stop_on_upgrade, withdraw) = (false, false, false);
    #[cfg(target_os = "linux")]
    if upgrade {
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_cstm"), &installed).unwrap();
    }
    let start = || {
        let mut cmd = if upgrade {
            configure(Command::new(&installed), target)
        } else {
            command(target)
        };
        if upgrade {
            cmd.env("CSTM_SERVICE_EXECUTABLE", &installed)
                .env_remove("SYSTEMD_EXEC_PID")
                .env("INVOCATION_ID", "test");
        }
        tokio::process::Command::from(cmd)
            .args(["daemon", "run"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    };

    timeout(Duration::from_secs(15), async {
        if matches!(scenario, Scenario::Accepted) {
            // Stop while the WebSocket handshake is waiting. No turn could
            // have begun. Immediate restart must still deliver this job.
            let mut child = start();
            let (_blocked, _) = server.accept().await.unwrap();
            assert_eq!(run(target, &["inbox"])[0]["state"], "sending");
            assert_eq!(run(target, &["daemon", "stop"])["running"], false);
            assert_eq!(run(target, &["inbox"])[0]["state"], "pending");
            assert!(child.wait().await.unwrap().success());
            rusqlite::Connection::open(home.path().join("state/state.sqlite"))
                .unwrap()
                .execute("UPDATE messages SET due=0", [])
                .unwrap();
        }
        let mut child = start();
        use tokio::io::{AsyncBufReadExt, BufReader};
        let mut log = upgrade.then(|| BufReader::new(child.stderr.take().unwrap()).lines());
        let (socket, _) = server.accept().await.unwrap();
        let mut ws = accept_hdr_async(socket, check_auth).await.unwrap();
        let mut methods = Vec::new();
        let mut stop = None;
        while let Some(Ok(Message::Text(text))) = ws.next().await {
            let data: Value = serde_json::from_str(&text).unwrap();
            let method = data["method"].as_str().unwrap();
            methods.push(method.to_owned());
            let result = match method {
                "initialize" => json!({}),
                "initialized" => continue,
                "thread/read" => {
                    assert_eq!(data["params"]["threadId"], "abc");
                    if matches!(scenario, Scenario::Rejoin) {
                        assert_eq!(run(target, &["inbox"])[0]["state"], "sending");
                        run(target, &["leave"]);
                        run(target, &["create", "second"]);
                        run(target, &["join", "second", "--as", "target"]);
                        assert_eq!(run(target, &["inbox"]), json!([]));
                    }
                    json!({"thread":{"id":"abc","status":{"type":"idle"}}})
                }
                "turn/start" => {
                    assert!(!matches!(scenario, Scenario::Rejoin));
                    let p = &data["params"];
                    assert_eq!(p["threadId"], "abc");
                    assert_eq!(p["input"], json!([]));
                    let prompt = p["toolOutput"]["output"].as_str().unwrap();
                    assert!(prompt.contains("review this") && prompt.contains("inbox --id"));
                    assert!(!prompt.contains("hidden suffix"));
                    let payload: Value =
                        serde_json::from_str(prompt.split_once('\n').unwrap().1).unwrap();
                    assert_eq!(payload["truncated"], true);
                    assert!(payload.get("body").is_none());
                    assert_eq!(
                        run(sender, &["history", "target"])[0]["acknowledged_at"],
                        Value::Null
                    );
                    if let Scenario::Error(code, progress, _) = scenario {
                        if progress {
                            ws.send(Message::text(
                                json!({"method":"turn/started","params":{"threadId":"abc"}})
                                    .to_string(),
                            ))
                            .await
                            .unwrap();
                        }
                        ws.send(Message::text(
                            json!({"id":data["id"],"error":{"code":code,"message":"fixture"}})
                                .to_string(),
                        ))
                        .await
                        .unwrap();
                        break;
                    }
                    // Delay acceptance until shutdown has actually begun.
                    if upgrade {
                        let next = home.path().join("next");
                        fs::copy(env!("CARGO_BIN_EXE_cstm"), &next).unwrap();
                        fs::rename(next, &installed).unwrap();
                        let event = log.as_mut().unwrap().next_line().await.unwrap().unwrap();
                        assert!(event.contains("executable replaced"), "{event}");
                        assert!(child.try_wait().unwrap().is_none());
                        assert_eq!(run(target, &["inbox"])[0]["state"], "sending");
                        if withdraw {
                            fs::remove_file(&installed).unwrap();
                        }
                    }
                    if !upgrade || stop_on_upgrade {
                        let mut stopping = tokio::process::Command::from(command(target))
                            .args(["daemon", "stop"])
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::piped())
                            .kill_on_drop(true)
                            .spawn()
                            .unwrap();
                        sleep(Duration::from_millis(300)).await;
                        assert!(stopping.try_wait().unwrap().is_none());
                        stop = Some(stopping);
                    }
                    if matches!(scenario, Scenario::FailedDrain) {
                        rusqlite::Connection::open(home.path().join("state/state.sqlite"))
                            .unwrap().execute_batch(
                                "CREATE TRIGGER fail_receipt BEFORE UPDATE OF state ON messages
                                 WHEN NEW.state='submitted' BEGIN SELECT RAISE(ABORT,'failed receipt'); END;"
                            ).unwrap();
                    }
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
        if matches!(scenario, Scenario::FailedDrain) {
            let stopped = stop.unwrap().wait_with_output().await.unwrap();
            let daemon = child.wait_with_output().await.unwrap();
            assert!(!stopped.status.success());
            assert!(String::from_utf8_lossy(&stopped.stderr).contains("clean shutdown"));
            assert!(!daemon.status.success());
            assert!(String::from_utf8_lossy(&daemon.stderr).contains("failed receipt"));
            assert_eq!(run(target, &["inbox"])[0]["state"], "sending");
            return;
        }
        if matches!(scenario, Scenario::Rejoin) {
            assert_eq!(methods, ["initialize", "initialized", "thread/read"]);
            let db = rusqlite::Connection::open(home.path().join("state/state.sqlite")).unwrap();
            let state: String = db
                .query_row("SELECT state FROM messages WHERE kind='dm'", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(state, "cancelled");
        } else {
            assert_eq!(
                methods,
                ["initialize", "initialized", "thread/read", "turn/start"]
            );
            while run(target, &["inbox"])[0]["state"] == "sending" {
                sleep(Duration::from_millis(30)).await;
            }
            let expected = if let Scenario::Error(_, _, state) = scenario {
                state
            } else {
                "submitted"
            };
            assert_eq!(run(target, &["inbox"])[0]["state"], expected);
        }
        if withdraw {
            let event = log.as_mut().unwrap().next_line().await.unwrap().unwrap();
            assert!(event.contains("resuming work"), "{event}");
            assert!(child.try_wait().unwrap().is_none());
            assert_eq!(run(target, &["daemon", "status"])["running"], true);
            let next = home.path().join("next");
            fs::copy(env!("CARGO_BIN_EXE_cstm"), &next).unwrap();
            fs::rename(next, &installed).unwrap();
        }
        if upgrade && !stop_on_upgrade {
            assert_eq!(child.wait().await.unwrap().code(), Some(75));
            assert_eq!(run(target, &["daemon", "status"])["running"], false);
            // The replacement must obtain the lock without replaying the DM.
            child = start();
            while run(target, &["daemon", "status"])["running"] != true {
                sleep(Duration::from_millis(30)).await;
            }
            assert!(timeout(Duration::from_millis(700), server.accept()).await.is_err());
            assert_eq!(run(target, &["inbox"])[0]["state"], "submitted");
        }
        if let Some(mut stopping) = stop {
            assert!(stopping.wait().await.unwrap().success());
        } else {
            assert_eq!(run(target, &["daemon", "status"])["running"], true);
            assert_eq!(run(target, &["daemon", "stop"])["running"], false);
        }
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
