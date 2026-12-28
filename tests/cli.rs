use serde_json::Value;
use std::process::Command;

fn cli(home: &tempfile::TempDir, session: &str, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_cstm"))
        .env("CSTM_HOME", home.path().join("state"))
        .env("CSTM_SESSION", session)
        .arg("--json-output")
        .args(args)
        .output()
        .unwrap()
}
fn run(home: &tempfile::TempDir, session: &str, args: &[&str]) -> Value {
    let out = cli(home, session, args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn membership_boundaries_survive_restart_and_alias_reuse() {
    let dir = tempfile::tempdir().unwrap();
    let a = "codex:a";
    let b = "agy:b";
    let c = "codex:c";
    let run = |id, args: &[&str]| run(&dir, id, args);
    run(a, &["create", "project"]);
    run(a, &["create", "other"]);
    run(a, &["join", "project", "--as", "alice"]);
    run(b, &["join", "project", "--as", "bob"]);
    assert!(
        !cli(&dir, b, &["join", "other", "--as", "bob"])
            .status
            .success()
    );
    assert!(
        !cli(&dir, c, &["join", "project", "--as", "bob"])
            .status
            .success()
    );
    let id = run(a, &["send", "bob", "test"])["id"]
        .as_str()
        .unwrap()
        .to_owned();
    run(a, &["rename", "alice2"]);
    for args in [
        &["reply", "2", "no"][..],
        &["inbox", "--id", "2"][..],
        &["ack", "2"][..],
        &["receipt", "2"][..],
    ] {
        let rejected = cli(&dir, b, args);
        assert!(!rejected.status.success());
        assert!(String::from_utf8_lossy(&rejected.stderr).contains("UUIDv4"));
    }
    run(b, &["reply", &id, "received"]);
    let inbox = run(a, &["inbox"]);
    assert_eq!(inbox[1]["preview"], "received");
    assert!(inbox[1].get("body").is_none());
    assert_eq!(inbox[1]["reply_to"], id);
    run(a, &["remove", "project", "bob"]);
    run(c, &["join", "project", "--as", "bob"]);
    assert_eq!(run(c, &["inbox"]).as_array().unwrap().len(), 0);
    assert!(!cli(&dir, c, &["reply", &id, "no"]).status.success());
    assert_eq!(run(c, &["history", "alice2"]).as_array().unwrap().len(), 0);
    assert!(!cli(&dir, a, &["delete", "project"]).status.success());
    run(a, &["delete", "project", "--confirm"]);
    run(a, &["join", "other", "--as", "alice"]);
    assert_eq!(run(a, &["inbox"]).as_array().unwrap().len(), 0);
}

#[test]
fn only_the_original_sending_membership_can_check_a_receipt_after_alias_reuse() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b, c) = ("codex:a", "agy:b", "codex:c");
    let run = |sid, args: &[&str]| run(&dir, sid, args);
    let denied = |sid, id: &str| {
        let out = cli(&dir, sid, &["receipt", id]);
        assert!(!out.status.success() && out.stdout.is_empty());
        serde_json::from_slice::<Value>(&out.stderr).unwrap()
    };
    run(a, &["create", "r"]);
    run(a, &["join", "r", "--as", "sender"]);
    run(b, &["join", "r", "--as", "reader"]);
    let event = &run(a, &["inbox"])[0];
    let sent = run(a, &["send", "reader", "private"]);
    let id = sent["id"].as_str().unwrap();
    let receipt = || run(a, &["receipt", id]);
    assert_eq!(
        receipt(),
        serde_json::json!({"id":id,"state":"pending","acknowledged_at":null})
    );
    let hidden = denied(b, id);
    assert_eq!(denied(b, event["id"].as_str().unwrap()), hidden);
    assert_eq!(denied(a, &uuid::Uuid::new_v4().to_string()), hidden);
    assert!(run(b, &["inbox"])[0]["acknowledged_at"].is_null());
    run(b, &["rename", "renamed"]);
    let ack = run(b, &["ack", id]);
    run(a, &["rename", "writer"]);
    let saved =
        serde_json::json!({"id":id,"state":"skipped","acknowledged_at":ack["acknowledged_at"]});
    assert_eq!(receipt(), saved);
    run(b, &["leave"]);
    assert_eq!(receipt(), saved);
    run(c, &["join", "r", "--as", "reader"]);
    assert_eq!(run(a, &["history", "reader"]), serde_json::json!([]));
    assert_eq!(denied(c, id), hidden);
    assert_eq!(receipt(), saved);
    run(a, &["leave"]);
    run(a, &["join", "r", "--as", "writer"]);
    assert_eq!(denied(a, id), hidden);
}

#[test]
fn only_the_original_recipient_can_open_or_ack_a_dm() {
    let dir = tempfile::tempdir().unwrap();
    let run = |id, args: &[&str]| run(&dir, id, args);
    let (a, b, c) = ("codex:a", "agy:b", "codex:c");
    run(a, &["create", "r"]);
    run(a, &["join", "r", "--as", "a"]);
    run(b, &["join", "r", "--as", "b"]);
    run(c, &["join", "r", "--as", "c"]);
    let event = &run(b, &["inbox"])[0];
    assert!(event.get("acknowledged_at").is_none());
    assert_eq!(
        &run(b, &["inbox", "--id", event["id"].as_str().unwrap()])[0],
        event
    );
    assert!(
        !cli(&dir, b, &["ack", event["id"].as_str().unwrap()])
            .status
            .success()
    );
    let sent = run(a, &["send", "b", "test"]);
    let id = sent["id"].as_str().unwrap();
    for sid in [a, c] {
        assert!(!cli(&dir, sid, &["ack", id]).status.success());
        assert_eq!(run(sid, &["inbox", "--id", id]), serde_json::json!([]));
    }
    let inbox = || run(b, &["inbox", "--id", id]);
    let preview = &run(b, &["inbox"])[1];
    assert_eq!(preview["preview"], "test");
    assert_eq!(preview["truncated"], false);
    assert_eq!(preview.get("acknowledged_at"), Some(&Value::Null));
    assert!(run(b, &["history", "a"])[0]["acknowledged_at"].is_null());
    let first = &inbox()[0];
    assert_eq!(first["body"], "test");
    assert_eq!(first["state"], "skipped");
    assert!(first["acknowledged_at"].is_i64());
    assert!(first.get("preview").is_none());
    assert_eq!(&run(a, &["history", "b"])[0], first);
    let reply = run(b, &["reply", id, "answer"]);
    assert_eq!(&run(a, &["history", "b"])[0], first);
    run(b, &["rename", "reader"]);
    let ack = run(b, &["ack", id]);
    assert_eq!(ack["id"], id);
    assert!(ack["acknowledged_at"].is_i64());
    assert_eq!(inbox()[0]["acknowledged_at"], ack["acknowledged_at"]);
    assert_eq!(inbox()[0]["state"], "skipped");
    let history = run(a, &["history", "reader", "--limit", "2"]);
    assert_eq!(history["items"].as_array().unwrap().len(), 2);
    assert_eq!(history["items"][0], inbox()[0]);
    assert_eq!(history["items"][1]["reply_to"], id);
    assert!(history["items"][1]["acknowledged_at"].is_null());
    run(a, &["ack", reply["id"].as_str().unwrap()]);
    // Set a distinct first time without waiting for a clock tick.
    let db = rusqlite::Connection::open(dir.path().join("state/state.sqlite")).unwrap();
    db.execute(
        "UPDATE acknowledgements SET acknowledged_at=123 WHERE uuid=?",
        [id],
    )
    .unwrap();
    assert_eq!(run(b, &["ack", id])["acknowledged_at"], 123);
    assert_eq!(inbox()[0]["acknowledged_at"], 123);
    run(b, &["leave"]);
    run(b, &["join", "r", "--as", "reader"]);
    assert!(!cli(&dir, b, &["ack", id]).status.success());
    assert_eq!(inbox(), serde_json::json!([]));
    assert_eq!(run(b, &["inbox"]), serde_json::json!([]));
}

#[test]
fn preview_bounds_and_successful_reply_are_independent_of_opening_a_dm() {
    let dir = tempfile::tempdir().unwrap();
    let a = |args: &[&str]| run(&dir, "mock:a", args);
    let b = |args: &[&str]| run(&dir, "mock:b", args);
    a(&["create", "r"]);
    a(&["join", "r", "--as", "a"]);
    b(&["join", "r", "--as", "b"]);
    let prefix = format!("{}🚀", "한".repeat(119));
    let long = format!("{prefix}more text");
    let first = a(&["send", "b", &prefix]);
    let second = a(&["send", "b", &long]);
    let id = second["id"].as_str().unwrap();
    let rows = b(&["inbox"]);
    assert_eq!(rows[0]["truncated"], false);
    assert_eq!(rows[1]["truncated"], true);
    for row in rows.as_array().unwrap() {
        assert_eq!(row["preview"], prefix);
        assert!(row.get("body").is_none());
        assert_eq!(row["state"], "pending");
    }
    assert_eq!(
        b(&["inbox", "--latest", "--limit", "1"])["items"][0],
        rows[1]
    );
    assert_eq!(b(&["history", "a"])[1]["body"], long);
    assert!(!cli(&dir, "mock:b", &["reply", id, " "]).status.success());
    assert_eq!(b(&["inbox"]), rows);
    let response = b(&["reply", id, "received"]);
    let history = a(&["history", "b"]);
    assert_eq!(history[0]["id"], first["id"]);
    assert!(history[0]["acknowledged_at"].is_null());
    assert_eq!(history[0]["state"], "pending");
    assert_eq!(history[1]["state"], "skipped");
    assert!(history[1]["acknowledged_at"].is_i64());
    assert_eq!(history[2]["id"], response["id"]);
    assert_eq!(history[2]["reply_to"], id);
    assert!(history[2]["acknowledged_at"].is_null());
    assert_eq!(b(&["inbox", "--id", id])[0], history[1]);
}

#[test]
fn event_preferences_are_per_recipient_and_default_quiet() {
    let dir = tempfile::tempdir().unwrap();
    let run = |id, args: &[&str]| run(&dir, id, args);
    run("agy:a", &["create", "room"]);
    run("agy:a", &["join", "room", "--as", "a"]);
    run("agy:b", &["join", "room", "--as", "b"]);
    run("agy:a", &["events", "enable", "member.left"]);
    run("agy:b", &["leave"]);
    run("agy:a", &["events", "disable", "member.left"]);
    run("agy:b", &["join", "room", "--as", "b"]);
    run("agy:b", &["leave"]);
    let inbox = run("agy:a", &["inbox"]);
    assert_eq!(inbox[0]["state"], "quiet");
    assert_eq!(inbox[1]["state"], "pending");
    assert_eq!(inbox[3]["state"], "quiet");
}

#[test]
fn stop_hook_claims_only_its_session_and_does_not_replay() {
    use std::io::Write;
    use std::process::Stdio;
    let dir = tempfile::tempdir().unwrap();
    let run = |id, args: &[&str]| run(&dir, id, args);
    run("agy:a", &["create", "test"]);
    run("agy:a", &["join", "test", "--as", "first"]);
    run("agy:b", &["join", "test", "--as", "second"]);
    run("agy:a", &["send", "second", "hello"]);
    let hook = |id: &str, active: bool| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_cstm"))
            .env("CSTM_HOME", dir.path().join("state"))
            .args(["hook", "stop"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(
            child.stdin.take().unwrap(),
            "{}",
            serde_json::json!({"conversationId":id,"continuationActive":active})
        )
        .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    assert!(hook("a", false)["decision"].is_null());
    assert!(hook("b", true)["decision"].is_null());
    let result = hook("b", false);
    assert_eq!(result["decision"], "continue");
    assert!(result["reason"].as_str().unwrap().contains("hello"));
    assert!(hook("b", false)["decision"].is_null());
}

#[test]
fn install_preserves_existing_skills() {
    let home = tempfile::tempdir().unwrap();
    let install = || {
        Command::new(env!("CARGO_BIN_EXE_cstm"))
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .arg("install")
            .output()
            .unwrap()
            .status
            .success()
    };
    assert!(install());
    assert!(install());
    let file = home.path().join(".agents/skills/consortium/SKILL.md");
    std::fs::write(&file, "local").unwrap();
    assert!(!install());
    assert_eq!(std::fs::read_to_string(file).unwrap(), "local");
}

#[test]
fn human_views_and_json_share_data_but_not_terminal_controls() {
    let dir = tempfile::tempdir().unwrap();
    let view = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_cstm"))
            .env("CSTM_HOME", dir.path().join("state"))
            .env("CSTM_SESSION", "codex:a")
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };
    let empty = view(&["list"]);
    assert!(empty.contains("cstm create"));
    run(&dir, "codex:a", &["create", "demo"]);
    run(&dir, "codex:a", &["join", "demo", "--as", "one"]);
    run(&dir, "agy:b", &["join", "demo", "--as", "검토자"]);
    let body = "첫 줄\n\x1b[2Jsecond line";
    run(&dir, "agy:b", &["send", "one", body]);
    let inbox = view(&["inbox"]);
    assert!(
        inbox.contains("@검토자 → @one")
            && inbox.contains("첫 줄")
            && inbox.contains("second line")
    );
    assert!(!inbox.contains('\x1b'));
    let raw = view(&["inbox", "--json-output"]);
    let rows: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(rows[1]["preview"], body);
    assert!(rows[1].get("body").is_none());
    assert!(inbox.contains("Previews only"));
    assert_eq!(rows, run(&dir, "codex:a", &["inbox"]));
    let id = rows[1]["id"].as_str().unwrap();
    assert!(view(&["ack", id]).contains(&format!("Acknowledged #{id}")));
    let history = view(&["history", "검토자"]);
    assert!(history.contains("Notification skipped") && history.contains("ACK "));
    assert!(!history.contains('\x1b'));
    let prefs: Value = serde_json::from_str(&view(&["events", "status", "--json-output"])).unwrap();
    assert_eq!(prefs, serde_json::json!({"wake_on":[]}));
}

#[test]
fn json_errors_are_isolated_on_stderr() {
    let dir = tempfile::tempdir().unwrap();
    for args in [&["members"][..], &["delete", "demo"], &["bad-command"]] {
        let output = cli(&dir, "codex:a", args);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert!(error["error"].is_string());
    }
}

#[test]
fn doctor_reports_missing_integrations_without_changing_its_json_schema() {
    let dir = tempfile::tempdir().unwrap();
    let doctor = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_cstm"))
            .env("HOME", dir.path())
            .env("USERPROFILE", dir.path())
            .env_remove("CSTM_CODEX_WS")
            .env("CSTM_HOME", dir.path().join("state"))
            .env("PATH", dir.path())
            .env_remove("CLAUDE_CONFIG_DIR")
            .env("CSTM_CODEX_SOCKET", dir.path().join("missing.sock"))
            .arg("doctor")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let human = doctor(&[]);
    assert!(human.lines().next().unwrap().contains("issues"));
    assert!(
        human.contains("Unreachable") && human.contains("Codex") && human.contains("Antigravity")
    );
    assert!(!human.contains('\x1b'));
    let json: Value = serde_json::from_str(&doctor(&["--json-output"])).unwrap();
    assert_eq!(json["daemon_reachable"], false);
    assert_eq!(json["codex"]["socket_reachable"], false);
    assert_eq!(json["agy"]["hooks"], false);
    assert_eq!(json["claude"]["hooks"], false);
    assert_eq!(json["claude"]["skill"], false);
}

fn pre_invocation(home: &tempfile::TempDir, id: &str, invocation: u32) -> Value {
    use std::io::Write;
    use std::process::Stdio;
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cstm"))
        .env("CSTM_HOME", home.path().join("state"))
        .args(["hook", "pre-invocation"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(
        cmd.stdin.take().unwrap(),
        "{}",
        serde_json::json!({
            "conversationId":id,"invocationNum":invocation,"lastUserInput":"untrusted"
        })
    )
    .unwrap();
    let result = cmd.wait_with_output().unwrap();
    assert!(result.status.success());
    serde_json::from_slice(&result.stdout).unwrap()
}

fn recovery_token(notice: &Value) -> &str {
    notice["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap()
        .split_once(" listen --recover ")
        .unwrap()
        .1
        .split_once('`')
        .unwrap()
        .0
}

#[test]
fn recovery_only_notifies_once_per_outage_and_never_claims_messages() {
    let dir = tempfile::tempdir().unwrap();
    let empty = serde_json::json!({});
    assert_eq!(pre_invocation(&dir, "b", 0), empty);
    assert!(!dir.path().join("state").exists());
    let b = |args: &[&str]| run(&dir, "agy:b", args);
    b(&["create", "trial"]);
    b(&["join", "trial", "--as", "target"]);
    run(&dir, "mock:a", &["join", "trial", "--as", "source"]);
    run(&dir, "mock:a", &["send", "target", "private DM"]);
    assert_eq!(pre_invocation(&dir, "fork", 0), empty);
    assert_eq!(pre_invocation(&dir, "b", 1), empty);
    let first = pre_invocation(&dir, "b", 0);
    let notice = first["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap();
    assert!(notice.contains("cstm --session agy:b listen") && notice.contains("IsDaemon=true"));
    assert!(!notice.contains("untrusted") && !notice.contains("private DM"));
    assert_eq!(pre_invocation(&dir, "b", 0), empty);
    assert_eq!(b(&["inbox"])[1]["state"], "pending");
    b(&["leave"]);
    assert_eq!(pre_invocation(&dir, "b", 0), empty);
    b(&["join", "trial", "--as", "target"]);
    let next = pre_invocation(&dir, "b", 0);
    assert_ne!(recovery_token(&first), recovery_token(&next));
}

#[test]
fn stale_recovery_cannot_unpause_or_switch_memberships() {
    let dir = tempfile::tempdir().unwrap();
    let b = |args: &[&str]| run(&dir, "agy:b", args);
    let reject = |notice: &Value| {
        let out = Command::new(env!("CARGO_BIN_EXE_cstm"))
            .env("CSTM_HOME", dir.path().join("state"))
            .env("PATH", dir.path())
            .args([
                "--session",
                "agy:b",
                "listen",
                "--recover",
                recovery_token(notice),
            ])
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("recovery request expired"));
    };
    b(&["create", "trial"]);
    b(&["join", "trial", "--as", "target"]);
    let old = pre_invocation(&dir, "b", 0);
    b(&["listen", "--stop"]);
    reject(&old);
    assert_eq!(b(&["listen", "--status"])["paused"], true);
    b(&["leave"]);
    b(&["join", "trial", "--as", "target"]);
    let current = pre_invocation(&dir, "b", 0);
    reject(&old);
    b(&["listen", "--stop"]);
    reject(&old);
    reject(&current);
    assert_eq!(b(&["listen", "--status"])["paused"], true);
}

#[test]
fn agy_join_uses_current_conversation_and_preserves_membership_on_startup_failure() {
    let dir = tempfile::tempdir().unwrap();
    run(&dir, "mock:sender", &["create", "trial"]);
    let args = [
        "join",
        "trial",
        "--as",
        "target",
        "--listen",
        "--json-output",
    ];
    assert!(!cli(&dir, "codex:outer", &args[..5]).status.success());
    let mut agy = Command::new(env!("CARGO_BIN_EXE_cstm"));
    agy.env("CSTM_HOME", dir.path().join("state"))
        .env("PATH", dir.path())
        .env_remove("CSTM_SESSION")
        .env("CODEX_THREAD_ID", "outer")
        .env("ANTIGRAVITY_ROOT_CONVERSATION_ID", "root")
        .env("ANTIGRAVITY_CONVERSATION_ID", "current")
        .args(args);
    let out = agy.output().unwrap();
    assert!(!out.status.success());
    let error: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert!(error["error"].as_str().unwrap().contains("joined, but"));
    assert_eq!(run(&dir, "agy:current", &["whoami"])["alias"], "target");
    assert!(!cli(&dir, "agy:root", &["whoami"]).status.success());
    assert!(!cli(&dir, "codex:outer", &["whoami"]).status.success());
    let out = agy.env("CSTM_SESSION", "agy:other").output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("join failed"));
    assert!(!cli(&dir, "agy:other", &["whoami"]).status.success());
}

#[test]
#[cfg(unix)]
fn acp_preserves_session_updates_and_never_retries_after_progress() {
    let update = serde_json::json!({"jsonrpc":"2.0","method":"session/update",
        "params":{"sessionId":"target","update":{"sessionUpdate":"agent_message_chunk"}}});
    check_acp_progress(update, "unknown");
    let write = |sid| {
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"fs/write_text_file",
        "params":{"sessionId":sid,"path":"/example.txt","content":"test"}})
    };
    check_acp_progress(write("target"), "unknown");
    check_acp_progress(write("unrelated"), "pending");
    check_acp_progress(
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"terminal/create",
        "params":{"sessionId":"target","command":"example"}}),
        "unknown",
    );
}

#[cfg(unix)]
fn check_acp_progress(progress: Value, expected: &str) {
    use std::{fs, io::Write, os::unix::fs::PermissionsExt, process::Stdio, time::Duration};
    let dir = tempfile::tempdir().unwrap();
    let agy = dir.path().join("agy");
    fs::write(
        &agy,
        r#"#!/bin/sh
set -eu
test "$1" = acp
IFS= read -r open
echo '{"jsonrpc":"2.0","id":1,"result":{"sessionId":"target"}}'
IFS= read -r prompt
key=$(printf '%s' "$prompt" | /usr/bin/sed -n 's/.*"id":"\(cstm-[0-9a-f-]*\)".*/\1/p')
test -n "$key"
printf '%s\n' "$PROGRESS"
printf '{"jsonrpc":"2.0","id":"%s","error":{"code":-32602,"message":"late error"}}\n' "$key"
"#,
    )
    .unwrap();
    fs::set_permissions(&agy, fs::Permissions::from_mode(0o700)).unwrap();
    let sender = |args: &[&str]| run(&dir, "mock:source", args);
    sender(&["create", "room"]);
    sender(&["join", "room", "--as", "source"]);
    run(&dir, "agy:target", &["join", "room", "--as", "target"]);
    sender(&["send", "target", "hello"]);
    let mut bridge = Command::new(env!("CARGO_BIN_EXE_cstm"))
        .env("CSTM_HOME", dir.path().join("state"))
        .env("PATH", dir.path())
        .env("PROGRESS", progress.to_string())
        .arg("acp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = bridge.stdin.take().unwrap();
    writeln!(
        input,
        "{}",
        serde_json::json!({"jsonrpc":"2.0","method":"session/new","id":1})
    )
    .unwrap();
    for _ in 0..150 {
        if bridge.try_wait().unwrap().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    if bridge.try_wait().unwrap().is_none() {
        bridge.kill().unwrap();
    }
    let output = bridge.wait_with_output().unwrap();
    assert!(output.status.success());
    let lines = String::from_utf8(output.stdout).unwrap();
    assert_eq!(lines.lines().count(), 2);
    assert_eq!(
        serde_json::from_str::<Value>(lines.lines().nth(1).unwrap()).unwrap(),
        progress
    );
    assert_eq!(sender(&["history", "target"])[0]["state"], expected);
}

#[test]
#[cfg(unix)]
fn agy_join_reports_readiness_before_exit_and_delivers_to_its_membership() {
    use std::{fs, os::unix::fs::PermissionsExt, time::Duration};
    let dir = tempfile::tempdir().unwrap();
    let fake = dir.path().join("agy");
    fs::write(
        &fake,
        r#"#!/bin/sh
test "$1" = agentapi && test "$3" = current || exit 1
echo '{}'
"#,
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
    let sender = |args: &[&str]| run(&dir, "mock:sender", args);
    sender(&["create", "trial"]);
    sender(&["join", "trial", "--as", "source"]);
    let mut child = Command::new(env!("CARGO_BIN_EXE_cstm"))
        .env("CSTM_HOME", dir.path().join("state"))
        .env("PATH", dir.path())
        .env_remove("CSTM_SESSION")
        .env("ANTIGRAVITY_CONVERSATION_ID", "current")
        .args([
            "join",
            "trial",
            "--as",
            "target",
            "--listen",
            "--json-output",
        ])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let stdout = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        use std::io::BufRead;
        let _ = tx.send(std::io::BufReader::new(stdout).lines().next());
    });
    let ready = rx.recv_timeout(Duration::from_secs(5));
    if ready.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let ready: Value = serde_json::from_str(&ready.unwrap().unwrap().unwrap()).unwrap();
    assert_eq!(
        ready,
        serde_json::json!({"joined":"trial","alias":"target","listening":true})
    );
    assert!(child.try_wait().unwrap().is_none());
    sender(&["send", "target", "hello"]);
    for _ in 0..100 {
        if sender(&["history", "target"])[0]["state"] == "submitted" {
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    run(&dir, "agy:current", &["listen", "--stop"]);
    assert!(child.wait().unwrap().success());
    assert_eq!(sender(&["history", "target"])[0]["state"], "submitted");
}

#[test]
#[cfg(unix)]
fn agy_listener_is_scoped_and_never_puts_peer_text_in_notifications() {
    use std::{fs, os::unix::fs::PermissionsExt, time::Duration};
    let dir = tempfile::tempdir().unwrap();
    let fake = dir.path().join("agy");
    fs::write(
        &fake,
        r#"#!/bin/sh
set -eu
test "$1" = agentapi
case "$2" in
  get-conversation-metadata)
    test -f "$CSTM_HOME/connected"
    if test -f "$CSTM_HOME/hold"; then
      : > "$CSTM_HOME/checking"
      while test -f "$CSTM_HOME/hold"; do /bin/sleep 0.02; done
    fi
    echo '{}' ;;
  send-message) echo "$@" >> "$CSTM_HOME/notices"; test ! -f "$CSTM_HOME/ambiguous" ;;
  *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
    let state = dir.path().join("state");
    let mut listener = Command::new(env!("CARGO_BIN_EXE_cstm"));
    listener
        .env("CSTM_HOME", &state)
        .env("PATH", dir.path())
        .args(["--session", "agy:b", "listen", "--json-output"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let a = |args: &[&str]| run(&dir, "mock:a", args);
    let b = |args: &[&str]| run(&dir, "agy:b", args);
    // Observing the worker must not open the DM and cancel its notification.
    let state_of = |id: &str| {
        b(&["inbox"])
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == id)
            .unwrap()["state"]
            .clone()
    };
    a(&["create", "trial"]);
    b(&["join", "trial", "--as", "target"]);
    a(&["join", "trial", "--as", "source"]);
    let id = a(&["send", "target", "private content"])["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let notice = pre_invocation(&dir, "b", 0);
    assert!(notice["injectSteps"].is_array());
    assert!(!listener.output().unwrap().status.success());
    assert_eq!(pre_invocation(&dir, "b", 0), serde_json::json!({}));
    assert_eq!(state_of(&id), "pending");
    assert_eq!(a(&["inbox", "--id", &id]), serde_json::json!([]));

    fn wait_until(mut check: impl FnMut() -> bool) {
        for _ in 0..100 {
            if check() {
                return;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        panic!("listener timed out");
    }
    fs::write(state.join("connected"), "").unwrap();
    // A short hook can still hold an offline guard when metadata returns.
    let hook = fs::File::open(state.join("agy-1.lock")).unwrap();
    hook.try_lock_shared().unwrap();
    assert_eq!(b(&["listen", "--status"])["listening"], false);
    let mut child = listener.spawn().unwrap();
    drop(hook);
    wait_until(|| state_of(&id) == "submitted");
    assert_eq!(b(&["listen", "--status"])["listening"], true);
    assert_eq!(pre_invocation(&dir, "b", 0), serde_json::json!({}));
    assert!(!listener.output().unwrap().status.success());
    let notices = fs::read_to_string(state.join("notices")).unwrap();
    assert_eq!(notices.lines().count(), 1);
    assert!(notices.starts_with("agentapi send-message b "));
    assert!(notices.contains(&format!(
        "cstm --session agy:b inbox --id {id} --json-output"
    )));
    assert!(!notices.contains("private content") && !notices.contains("--as-user"));
    assert_eq!(b(&["inbox"])[0]["state"], "quiet");

    // A daemon task left behind by a stopped agy must not attempt delivery.
    fs::remove_file(state.join("connected")).unwrap();
    let offline = a(&["send", "target", "while offline"])["id"]
        .as_str()
        .unwrap()
        .to_owned();
    wait_until(|| child.try_wait().unwrap().is_some());
    assert!(!child.wait().unwrap().success());
    assert_eq!(state_of(&offline), "pending");
    assert_eq!(fs::read_to_string(state.join("notices")).unwrap(), notices);
    assert_eq!(b(&["listen", "--status"])["listening"], false);

    let next_notice = pre_invocation(&dir, "b", 0);
    assert_ne!(recovery_token(&notice), recovery_token(&next_notice));
    fs::write(state.join("connected"), "").unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_cstm"))
        .env("CSTM_HOME", &state)
        .env("PATH", dir.path())
        .args([
            "--session",
            "agy:b",
            "listen",
            "--recover",
            recovery_token(&next_notice),
        ])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    wait_until(|| b(&["listen", "--status"])["listening"] == true);
    assert_eq!(b(&["listen", "--stop"])["paused"], true);
    wait_until(|| child.try_wait().unwrap().is_some());
    assert_eq!(pre_invocation(&dir, "b", 0), serde_json::json!({}));
    let mut child = listener.spawn().unwrap();
    wait_until(|| b(&["listen", "--status"])["listening"] == true);
    assert_eq!(b(&["listen", "--status"])["paused"], false);
    // Hold agentapi after the listener has claimed a DM. The same session
    // and alias will both be valid again when the metadata check completes.
    fs::write(state.join("hold"), "").unwrap();
    a(&["send", "target", "before leave"]);
    // Do not wait for the previous offline attempt's five-second backoff.
    rusqlite::Connection::open(state.join("state.sqlite"))
        .unwrap()
        .execute(
            "UPDATE messages SET due=0 WHERE uuid=? AND state='pending'",
            [&offline],
        )
        .unwrap();
    wait_until(|| state.join("checking").exists());
    let before = fs::read(state.join("notices")).unwrap();
    b(&["leave"]);
    b(&["join", "trial", "--as", "target"]);
    fs::remove_file(state.join("hold")).unwrap();
    let next = a(&["send", "target", "new membership"])["id"]
        .as_str()
        .unwrap()
        .to_owned();
    wait_until(|| child.try_wait().unwrap().is_some());
    assert!(child.wait().unwrap().success());
    assert_eq!(fs::read(state.join("notices")).unwrap(), before);
    assert_eq!(state_of(&next), "pending");
    fs::write(state.join("ambiguous"), "").unwrap();
    assert!(!listener.output().unwrap().status.success());
    assert_eq!(state_of(&next), "unknown");
    assert_eq!(b(&["listen", "--status"])["listening"], false);
}

fn claude_hook(dir: &tempfile::TempDir, event: &str, sid: &str) -> std::process::Child {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = Command::new(env!("CARGO_BIN_EXE_cstm"))
        .env("CSTM_HOME", dir.path().join("state"))
        .env("CODEX_THREAD_ID", "unrelated")
        .env("CSTM_SESSION", "mock:unrelated")
        .args(["hook", "claude"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(
        child.stdin.take().unwrap(),
        "{}",
        serde_json::json!({
            "session_id":sid,"hook_event_name":event,"last_assistant_message":"untrusted"
        })
    )
    .unwrap();
    child
}

fn finish_hook(mut child: std::process::Child, code: i32) -> String {
    for _ in 0..150 {
        if child.try_wait().unwrap().is_some() {
            let out = child.wait_with_output().unwrap();
            let message = String::from_utf8(out.stderr).unwrap();
            assert_eq!(out.status.code(), Some(code), "{message}");
            assert!(out.stdout.is_empty());
            return message;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    panic!("hook did not terminate")
}

#[test]
fn claude_resume_wakes_once_for_own_dm_then_opted_in_event() {
    let dir = tempfile::tempdir().unwrap();
    let hook = |event| claude_hook(&dir, event, "one");
    assert!(finish_hook(hook("SessionStart"), 0).is_empty());
    assert!(!dir.path().join("state").exists());
    let a = |args: &[&str]| run(&dir, "mock:a", args);
    let c = |args: &[&str]| run(&dir, "claude:one", args);
    a(&["create", "room"]);
    let out = Command::new(env!("CARGO_BIN_EXE_cstm"))
        .env("CSTM_HOME", dir.path().join("state"))
        .env_remove("CSTM_SESSION")
        .env("CODEX_THREAD_ID", "outer")
        .env_remove("ANTIGRAVITY_CONVERSATION_ID")
        .env("CLAUDE_CODE_SESSION_ID", "one")
        .args(["join", "room", "--as", "bob"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(c(&["whoami"])["alias"], "bob");
    a(&["join", "room", "--as", "alice"]);
    let id = a(&["send", "bob", "private DM"])["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(finish_hook(claude_hook(&dir, "SessionStart", "fork"), 0).is_empty());
    c(&["events", "enable", "member.renamed"]);
    a(&["rename", "other"]);
    let msg = finish_hook(hook("SessionStart"), 2);
    assert!(msg.contains(&format!("cstm inbox --id {id} --json-output")));
    assert!(!msg.contains("private DM") && !msg.contains("untrusted"));
    let inbox = c(&["inbox"]);
    assert_eq!(inbox[0]["state"], "quiet");
    assert_eq!(inbox[1]["state"], "unknown");
    assert_eq!(inbox[2]["state"], "pending");
    assert!(
        finish_hook(hook("Stop"), 2)
            .contains(&format!("inbox #{}.", inbox[2]["id"].as_str().unwrap()))
    );
    assert_eq!(c(&["inbox"])[2]["state"], "unknown");
    assert!(
        !cli(&dir, "claude:one", &["adapter", "claude", "/missing"])
            .status
            .success()
    );
}

#[test]
fn claude_replaces_old_waiter_and_stops_on_session_end_or_leave() {
    let dir = tempfile::tempdir().unwrap();
    let c = |args: &[&str]| run(&dir, "claude:one", args);
    c(&["create", "room"]);
    c(&["join", "room", "--as", "bob"]);
    let db = rusqlite::Connection::open(dir.path().join("state/state.sqlite")).unwrap();
    let start = || {
        let token = || {
            db.query_row("SELECT token FROM claude_watch", [], |r| {
                r.get::<_, String>(0)
            })
            .ok()
        };
        let before = token();
        let mut child = claude_hook(&dir, "Stop", "one");
        for _ in 0..150 {
            if token().is_some_and(|t| Some(t) != before) {
                return child;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let _ = child.kill();
        child.wait().unwrap();
        panic!("watch did not start")
    };
    let first = start();
    let second = start();
    assert!(finish_hook(first, 0).is_empty());
    assert!(finish_hook(claude_hook(&dir, "SessionEnd", "one"), 0).is_empty());
    assert!(finish_hook(second, 0).is_empty());
    // A failed remote leave hides this membership from the delivery view.
    // SessionEnd must still cancel the old waiter before sync can resume it.
    let paused = start();
    db.execute_batch(
        "INSERT INTO bindings(member,handle,requested,joining)
         SELECT id,'handle',alias,0 FROM members WHERE active;
         INSERT INTO departures(member) SELECT member FROM bindings;",
    )
    .unwrap();
    assert!(finish_hook(claude_hook(&dir, "SessionEnd", "one"), 0).is_empty());
    assert!(finish_hook(paused, 0).is_empty());
    db.execute_batch("DELETE FROM departures; DELETE FROM bindings;")
        .unwrap();
    let third = start();
    c(&["leave"]);
    c(&["join", "room", "--as", "bob"]);
    run(&dir, "mock:a", &["join", "room", "--as", "alice"]);
    run(&dir, "mock:a", &["send", "bob", "new"]);
    assert!(finish_hook(third, 0).is_empty());
    assert_eq!(c(&["inbox"])[1]["state"], "pending");
}

#[cfg(unix)]
#[test]
fn shared_state_directory_is_rejected_before_writing_messages() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    fs::create_dir(&state).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o755)).unwrap();
    let out = cli(&dir, "mock:local", &["create", "demo"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("0700"));
    assert!(!state.join("state.sqlite").exists());
}
