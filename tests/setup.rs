use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
};
fn isolated(home: &tempfile::TempDir) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_cstm"));
    isolate(&mut c, home);
    c
}
fn isolate(c: &mut Command, home: &tempfile::TempDir) {
    c.env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("LOCALAPPDATA", home.path().join(".local/state"))
        .env("CODEX_HOME", home.path().join(".codex"))
        .env_remove("CSTM_HOME")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("XDG_STATE_HOME")
        .env_remove("XDG_CONFIG_HOME");
}

#[cfg(unix)]
#[tokio::test]
async fn doctor_compares_the_running_daemon_with_the_selected_codex_profile() {
    use std::time::Duration;
    let home = tempfile::tempdir().unwrap();
    let command = |profile: &str| {
        let mut command = isolated(&home);
        command
            .env("PATH", home.path())
            .env("CODEX_HOME", home.path().join(profile))
            .env_remove("CSTM_CODEX_SOCKET")
            .env_remove("CSTM_CODEX_WS")
            .arg("--json-output");
        command
    };
    let read = |profile: &str, args: &[&str]| {
        let out = command(profile).args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let mut worker = tokio::process::Command::from(command("first"))
        .args(["daemon", "run"])
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while read("first", &["daemon", "status"])["running"] != true {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            read("second", &["doctor"])["codex"]["worker_matches"],
            false
        );
        let report = read("first", &["doctor"]);
        assert_eq!(report["codex"]["worker_matches"], true);
        assert_eq!(report["daemon_version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(report["daemon_binary_matches"], true);
        assert_eq!(report["daemon_auto_update"], false);
        let path = home.path().join(".local/state/cstm/daemon.target");
        let record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        // A v0.3.0 daemon reports the connection key but no version.
        let key: [u8; 32] = serde_json::from_value(record["codex"].clone()).unwrap();
        fs::write(&path, key).unwrap();
        let legacy = read("first", &["doctor"]);
        assert_eq!(legacy["codex"]["worker_matches"], true);
        assert!(legacy["daemon_version"].is_null());
        // A stale sidecar must not identify a different socket owner.
        let mut stale = record;
        stale["pid"] = json!(std::process::id());
        fs::write(&path, stale.to_string()).unwrap();
        let report = read("first", &["doctor"]);
        assert!(report["daemon_version"].is_null());
        assert!(report["codex"]["worker_matches"].is_null());
        read("first", &["daemon", "stop"]);
        assert!(worker.wait().await.unwrap().success());
        let stopped = read("first", &["doctor"]);
        assert!(stopped["codex"]["worker_matches"].is_null());
        assert!(stopped["daemon_version"].is_null());
        assert!(stopped["daemon_binary_matches"].is_null());
    })
    .await
    .unwrap();
}

#[cfg(unix)]
#[test]
fn codex_uninstall_checks_the_profile_before_comparing_identical_settings() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let codex = root.join("codex");
    fs::write(&codex,r#"#!/bin/sh
set -eu
file="$CODEX_HOME/mcp.json"
case "$2" in
  add) printf '{"enabled":true,"transport":{"type":"stdio","command":"%s","args":["mcp"]}}\n' "$5" > "$file" ;;
  get) if [ -f "$file" ]; then /bin/cat "$file"; else echo "No MCP server named" >&2; exit 1; fi ;;
  remove) /bin/rm "$file" ;;
  *) exit 1 ;;
esac
"#).unwrap();
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
    let invoke = |profile: &str, args: &[&str]| {
        let output = isolated(&home)
            .env("PATH", root)
            .env("CODEX_HOME", root.join(profile))
            .args(args)
            .arg("--json-output")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let a = root.join("a/mcp.json");
    let b = root.join("b/mcp.json");
    let skill = root.join(".agents/skills/consortium/SKILL.md");
    invoke("a", &["setup", "codex"]);
    fs::create_dir(root.join("b")).unwrap();
    fs::copy(&a, &b).unwrap();
    invoke("b", &["setup", "codex"]);
    invoke("c", &["setup", "codex"]);
    invoke("b", &["uninstall"]);
    assert!(a.exists() && b.exists() && skill.exists());
    symlink(root.join("a"), root.join("another-name")).unwrap();
    invoke("another-name", &["uninstall"]);
    assert!(!a.exists() && b.exists() && skill.exists());
    invoke("c", &["uninstall"]);
    assert!(!root.join("c/mcp.json").exists() && !skill.exists());
    let record = root.join(".local/state/cstm/setup.json");
    let old = json!({"mcp":serde_json::from_slice::<Value>(&fs::read(&b).unwrap()).unwrap()});
    fs::write(&record, old.to_string()).unwrap();
    let result = invoke("b", &["uninstall"]);
    assert!(result["notes"][0].as_str().unwrap().contains("unknown"));
    assert!(b.exists());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(record).unwrap()).unwrap(),
        old
    );
}

#[cfg(unix)]
#[test]
fn homebrew_upgrade_keeps_the_registered_hook_path() {
    let home = tempfile::tempdir().unwrap();
    let prefix = home.path().canonicalize().unwrap().join("brew");
    let opt = prefix.join("opt/cstm");
    let hooks = home.path().join(".gemini/config/hooks.json");
    fs::create_dir_all(opt.parent().unwrap()).unwrap();
    for version in ["1", "2"] {
        let keg = prefix.join("Cellar/cstm").join(version);
        let binary = keg.join("bin/cstm");
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::copy(env!("CARGO_BIN_EXE_cstm"), &binary).unwrap();
        if version == "2" {
            fs::remove_file(&opt).unwrap();
            fs::remove_dir_all(prefix.join("Cellar/cstm/1")).unwrap();
        }
        std::os::unix::fs::symlink(&keg, &opt).unwrap();
        let mut cmd = Command::new(&binary);
        isolate(&mut cmd, &home);
        let result = cmd.args(["setup", "agy"]).output().unwrap();
        assert!(result.status.success(), "{:?}", result.stderr);
        let config: Value = serde_json::from_slice(&fs::read(&hooks).unwrap()).unwrap();
        assert_eq!(
            config["consortium"]["Stop"][0]["command"],
            format!("'{}' hook stop", opt.join("bin/cstm").display())
        );
    }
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
    let call = |requests: &[(&str, Value)]| {
        let mut child = isolated(&home)
            .arg("mcp")
            .env("CODEX_THREAD_ID", "wrong")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pipe = child.stdin.take().unwrap();
        for (i, (sid, args)) in requests.iter().enumerate() {
            writeln!(pipe,"{}",json!({"jsonrpc":"2.0","id":i,"method":"tools/call","params":{"_meta":{"threadId":sid},"name":"consortium","arguments":args}})).unwrap();
        }
        drop(pipe);
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str::<Value>(s).unwrap()["result"].clone())
            .collect::<Vec<_>>()
    };
    let rows = call(&[
        ("a", json!({"action":"create","name":"demo"})),
        ("a", json!({"action":"join","name":"demo","alias":"one"})),
        ("b", json!({"action":"join","name":"demo","alias":"two"})),
        ("a", json!({"action":"send","alias":"two","body":"hello"})),
        ("b", json!({"action":"inbox"})),
        ("a", json!({"action":"delete","name":"demo"})),
        ("", json!({"action":"whoami"})),
        ("a", json!({"action":"whoami","session":"codex:b"})),
    ]);
    assert_eq!(rows.len(), 8);
    let read = |i: usize| {
        serde_json::from_str::<Value>(rows[i]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    assert_eq!(read(4)[0]["preview"], "hello");
    assert!(read(4)[0].get("body").is_none());
    assert!(read(4)[0]["acknowledged_at"].is_null());
    assert_eq!(rows[5]["isError"], true);
    assert_eq!(rows[6]["isError"], true);
    assert_eq!(read(7)["session"], "codex:a");

    let id = read(3)["id"].clone();
    let request = json!({"action":"receipt", "id":id, "session":"codex:a"});
    let receipts = call(&[("b", request.clone()), ("a", request)]);
    assert_eq!(receipts[0]["isError"], true);
    let sent: Value =
        serde_json::from_str(receipts[1]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        sent,
        json!({"id":id,"state":"pending","acknowledged_at":null})
    );
}

#[test]
fn shared_state_does_not_own_an_identical_copy_in_another_home() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let state = first.path().join("state");
    let cmd = |home: &tempfile::TempDir, args: &[&str]| {
        isolated(home)
            .env("CSTM_HOME", &state)
            .arg("--json-output")
            .args(args)
            .output()
            .unwrap()
    };
    assert!(cmd(&first, &["setup", "agy"]).status.success());
    let manifest = state.join("setup.json");
    let saved = fs::read(&manifest).unwrap();
    let paths = [
        ".gemini/config/hooks.json",
        ".agents/skills/consortium/SKILL.md",
    ];
    for path in paths {
        let target = second.path().join(path);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::copy(first.path().join(path), target).unwrap();
    }
    assert!(!cmd(&second, &["setup", "agy"]).status.success());
    assert!(cmd(&second, &["uninstall"]).status.success());
    assert_eq!(fs::read(&manifest).unwrap(), saved);
    for path in paths {
        assert!(second.path().join(path).exists());
    }
    assert!(cmd(&first, &["uninstall"]).status.success());
    for path in paths {
        assert!(!first.path().join(path).exists());
        assert!(second.path().join(path).exists());
    }
}

#[test]
fn pathless_install_records_are_preserved_until_explicit_setup() {
    let home = tempfile::tempdir().unwrap();
    let state = home.path().join("state");
    let run = |args: &[&str]| {
        let out = isolated(&home)
            .env("CSTM_HOME", &state)
            .args(args)
            .arg("--json-output")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    run(&["setup", "agy"]);
    let path = state.join("setup.json");
    let mut old: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    old.as_object_mut().unwrap().remove("locations").unwrap();
    fs::write(&path, old.to_string()).unwrap();
    let skill = home.path().join(".agents/skills/consortium/SKILL.md");
    let hooks = home.path().join(".gemini/config/hooks.json");
    assert!(
        run(&["uninstall"])["notes"][0]
            .as_str()
            .unwrap()
            .contains("path")
    );
    assert!(skill.exists() && hooks.exists());
    run(&["setup", "agy"]);
    run(&["uninstall"]);
    assert!(!skill.exists() && !hooks.exists());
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

#[test]
fn claude_setup_preserves_existing_hooks_and_settings_and_reverses_cleanly() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".claude");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("settings.json");
    let original = json!({"model":"custom","hooks":{"Stop":[{"hooks":[{"type":"command","command":"other"}]}],"SessionStart":[]}});
    fs::write(&path, original.to_string()).unwrap();
    let read = || serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();
    for _ in 0..2 {
        let out = isolated(&home)
            .args(["setup", "claude", "--json-output"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out);
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(result["agy_hooks"], false);
        assert_eq!(result["codex_mcp"], false);
        assert_eq!(result["claude_hooks"], true);
    }
    let settings = read();
    #[cfg(windows)]
    {
        let cmd = &settings["hooks"]["Stop"][1]["hooks"][0];
        assert_eq!(cmd["args"], json!(["hook", "claude"]));
        assert!(cmd["command"].as_str().unwrap().ends_with("cstm.exe"));
    }
    assert_eq!(settings["model"], "custom");
    assert_eq!(settings["hooks"]["Stop"].as_array().unwrap().len(), 2);
    assert_eq!(
        settings["hooks"]["Stop"][1]["hooks"][0]["asyncRewake"],
        true
    );
    assert_eq!(
        settings["hooks"]["SessionStart"][0]["hooks"][0]["asyncRewake"],
        true
    );
    assert!(settings["hooks"]["SessionEnd"][0]["hooks"][0]["asyncRewake"].is_null());
    let skill = dir.join("skills/consortium/SKILL.md");
    assert!(skill.is_file());
    assert!(
        isolated(&home)
            .arg("uninstall")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!skill.exists());
    assert_eq!(read(), original);
}

#[test]
fn claude_setup_refuses_conflicts_and_keeps_operator_edits() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join(".claude/settings.json");
    fs::create_dir(path.parent().unwrap()).unwrap();
    let setup = || isolated(&home).args(["setup", "claude"]).output().unwrap();
    fs::write(&path, r#"{"disableAllHooks":true}"#).unwrap();
    assert!(!setup().status.success());
    assert!(!home.path().join(".agents").exists());
    fs::write(&path, "{}").unwrap();
    assert!(setup().status.success());
    let mut settings: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    settings["hooks"]["Stop"][0]["hooks"][0]["timeout"] = json!(123);
    fs::write(&path, settings.to_string()).unwrap();
    assert!(!setup().status.success());
    let out = isolated(&home)
        .args(["uninstall", "--json-output"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["preserved_modified"],
        json!(["claude_hooks"])
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap(),
        json!({"hooks":{"Stop":settings["hooks"]["Stop"]}})
    );
}

#[cfg(not(target_os = "linux"))]
#[test]
fn unsupported_service_fails_before_writing_settings() {
    let home = tempfile::tempdir().unwrap();
    let out = isolated(&home)
        .args(["setup", "agy", "--service"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("systemd"));
    assert_eq!(home.path().read_dir().unwrap().count(), 0);
}
