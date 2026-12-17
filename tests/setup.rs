use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
};
fn isolated(home: &tempfile::TempDir) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_cstm"));
    c.env("HOME", home.path())
        .env("CODEX_HOME", home.path().join(".codex"))
        .env_remove("CSTM_HOME")
        .env_remove("XDG_STATE_HOME")
        .env_remove("XDG_CONFIG_HOME");
    c
}
#[test]
fn agy_setup_and_uninstall_only_manage_owned_entries() {
    let home = tempfile::tempdir().unwrap();
    let hooks = home.path().join(".gemini/config/hooks.json");
    fs::create_dir_all(hooks.parent().unwrap()).unwrap();
    let original = json!({"other":{"Stop":[{"command":"existing"}]}});
    fs::write(&hooks, original.to_string()).unwrap();
    let skill = home.path().join(".agents/skills/consortium/SKILL.md");
    for _ in 0..2 {
        assert!(
            isolated(&home)
                .args(["setup", "agy"])
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    let after: Value = serde_json::from_slice(&fs::read(&hooks).unwrap()).unwrap();
    assert_eq!(after["other"], original["other"]);
    assert!(
        after["consortium"]["Stop"][0]["command"]
            .as_str()
            .unwrap()
            .ends_with(" hook stop")
    );
    fs::write(&skill, "personal edits").unwrap();
    assert!(
        isolated(&home)
            .arg("uninstall")
            .output()
            .unwrap()
            .status
            .success()
    );
    let final_hooks: Value = serde_json::from_slice(&fs::read(&hooks).unwrap()).unwrap();
    assert_eq!(final_hooks, original);
    assert_eq!(fs::read_to_string(skill).unwrap(), "personal edits");
}
#[test]
fn conflicting_hook_prevents_partial_install() {
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join(".gemini/config/hooks.json");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let original = r#"{"consortium":{"custom":true}}"#;
    fs::write(&file, original).unwrap();
    assert!(
        !isolated(&home)
            .args(["setup", "agy"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(fs::read_to_string(file).unwrap(), original);
    assert!(
        !home
            .path()
            .join(".agents/skills/consortium/SKILL.md")
            .exists()
    );
}
#[test]
fn mcp_binds_each_call_to_its_thread_and_excludes_admin_actions() {
    let home = tempfile::tempdir().unwrap();
    let mut child = isolated(&home)
        .arg("mcp")
        .env("CODEX_THREAD_ID", "wrong")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut pipe = child.stdin.take().unwrap();
    for (i, (sid, args)) in [
        ("a", json!({"action":"create","name":"demo"})),
        ("a", json!({"action":"join","name":"demo","alias":"one"})),
        ("b", json!({"action":"join","name":"demo","alias":"two"})),
        ("a", json!({"action":"send","alias":"two","body":"hello"})),
        ("b", json!({"action":"inbox"})),
        ("a", json!({"action":"delete","name":"demo"})),
        ("", json!({"action":"whoami"})),
        ("a", json!({"action":"whoami","session":"codex:b"})),
    ]
    .iter()
    .enumerate()
    {
        writeln!(pipe,"{}",json!({"jsonrpc":"2.0","id":i,"method":"tools/call","params":{"_meta":{"threadId":sid},"name":"consortium","arguments":args}})).unwrap();
    }
    drop(pipe);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let rows = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str::<Value>(s).unwrap()["result"].clone())
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 8);
    let read = |i: usize| {
        serde_json::from_str::<Value>(rows[i]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    assert_eq!(read(4)[0]["body"], "hello");
    assert_eq!(rows[5]["isError"], true);
    assert_eq!(rows[6]["isError"], true);
    assert_eq!(read(7)["session"], "codex:a");
}

#[test]
fn only_upgrade_hooks_that_match_the_previous_install_record() {
    let home = tempfile::tempdir().unwrap();
    let setup = || isolated(&home).args(["setup", "agy"]).output().unwrap();
    let hooks = home.path().join(".gemini/config/hooks.json");
    let record = home.path().join(".local/state/cstm/setup.json");
    let read = |path: &std::path::Path| -> Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    };
    assert!(setup().status.success());
    let current = read(&hooks);
    assert!(
        current["consortium"]["PreInvocation"][0]["command"]
            .as_str()
            .unwrap()
            .ends_with(" hook pre-invocation")
    );
    let mut older = current.clone();
    older["consortium"]
        .as_object_mut()
        .unwrap()
        .remove("PreInvocation");
    fs::write(&hooks, older.to_string()).unwrap();
    // An operator's edit to the current version is not an old install.
    assert!(!setup().status.success());
    assert_eq!(read(&hooks), older);

    let mut manifest = read(&record);
    manifest["hooks"] = older["consortium"].clone();
    fs::write(&record, manifest.to_string()).unwrap();
    assert!(setup().status.success());
    assert_eq!(read(&hooks), current);
    assert_eq!(read(&record)["hooks"], current["consortium"]);
    assert!(
        isolated(&home)
            .arg("uninstall")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!hooks.exists());
}
