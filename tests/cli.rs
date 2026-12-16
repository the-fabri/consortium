use serde_json::Value;
use std::process::Command;

fn cli(home: &tempfile::TempDir, session: &str, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_cstm"))
        .env("CSTM_HOME", home.path().join("state"))
        .env("CSTM_SESSION", session)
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
    let id = run(a, &["send", "bob", "test"])["id"].to_string();
    run(a, &["rename", "alice2"]);
    run(b, &["reply", &id, "received"]);
    let inbox = run(a, &["inbox"]);
    assert_eq!(inbox[1]["body"], "received");
    assert_eq!(inbox[1]["reply_to"].to_string(), id);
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
