#![cfg(target_os = "linux")]
// Only the service manager is simulated. Both workers, their socket credentials,
// setup and doctor use the real executable in an isolated Homebrew layout.
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
use tokio::{
    process::Child,
    time::{sleep, timeout},
};

const SETUP: &[&str] = &["setup", "agy", "--service"];
const UNIT: &str = ".config/systemd/user/cstm.service";
const STATE: &str = ".local/state/cstm";
const COMMON: &str = ".config/systemd/user/service.d/10-defaults.conf";

fn binary(root: &Path) -> PathBuf {
    root.join("opt/cstm/bin/cstm")
}

fn legacy_unit(root: &Path) -> String {
    format!(
        "[Unit]\nDescription=Consortium local Codex delivery\n\n[Service]\nExecStart=\"{}\" daemon run\nRestart=on-failure\nRestartSec=5\nUMask=0077\n\n[Install]\nWantedBy=default.target\n",
        binary(root).display()
    )
}

fn install(root: &Path, version: &str) {
    let keg = root.join("Cellar/cstm").join(version);
    fs::create_dir_all(keg.join("bin")).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_cstm"), keg.join("bin/cstm")).unwrap();
    let opt = root.join("opt");
    fs::create_dir_all(&opt).unwrap();
    symlink(&keg, opt.join("next")).unwrap();
    fs::rename(opt.join("next"), opt.join("cstm")).unwrap();
}

fn fixture() -> tempfile::TempDir {
    let home = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let root = home.path();
    install(root, "1");
    let systemctl = root.join("systemctl");
    fs::write(
        &systemctl,
        r#"#!/bin/sh
set -eu
[ "$1" = --user ]
shift
echo "$*" >> "$HOME/log"
pid=0
if [ -f "$HOME/pid" ]; then read -r pid < "$HOME/pid"; fi
case "$1" in
    show)
        case "$4" in
            LoadState) echo not-found ;;
            *) echo "LoadState=loaded"
               echo "FragmentPath=${FRAGMENT-$HOME/.config/systemd/user/cstm.service}"
               defaults="$HOME/.config/systemd/user/service.d"
               if [ -n "${OVERRIDE-}" ]; then
                   echo "DropInPaths=$OVERRIDE"
               else
                   printf 'DropInPaths=%s/10-defaults.conf "%s/20 accounting.conf"\n' "$defaults" "$defaults"
               fi
               echo "NeedDaemonReload=${STALE-no}"
               echo "MainPID=$pid" ;;
        esac ;;
    is-active) echo active ;;
    is-enabled) echo enabled ;;
    daemon-reload)
        if [ -n "${REJECT_RELOAD-}" ] && [ ! -f "$HOME/reloaded" ]; then
            : > "$HOME/reloaded"
            exit 1
        fi
        if [ -n "${EDIT-}" ]; then echo '# edited' >> "$HOME/.config/systemd/user/cstm.service"; fi ;;
    enable) ;;
    disable) if [ "$pid" != 0 ]; then exec "$HOME/opt/cstm/bin/cstm" daemon stop; fi ;;
    try-restart) exec "$HOME/opt/cstm/bin/cstm" daemon stop ;;
    *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(systemctl, fs::Permissions::from_mode(0o700)).unwrap();
    let common = root.join(COMMON);
    fs::create_dir_all(common.parent().unwrap()).unwrap();
    fs::write(
        common.with_file_name("20 accounting.conf"),
        "[Service]\nCPUAccounting=yes\n",
    )
    .unwrap();
    fs::write(
        common,
        "# distro default\n[Service]\nTimeoutStopFailureMode=abort\n",
    )
    .unwrap();
    home
}

fn command(root: &Path) -> Command {
    let mut cmd = Command::new(binary(root));
    cmd.env_clear().env("HOME", root).env("PATH", root);
    cmd
}

fn read(root: &Path, args: &[&str]) -> Value {
    let out = command(root)
        .args(args)
        .arg("--json-output")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

async fn start(root: &Path, managed: bool) -> Child {
    launch(root, command(root), managed).await
}

async fn launch(root: &Path, mut cmd: Command, managed: bool) -> Child {
    if managed {
        cmd.env("CSTM_SERVICE_EXECUTABLE", binary(root))
            .env("INVOCATION_ID", "test");
    }
    let worker = tokio::process::Command::from(cmd)
        .args(["daemon", "run"])
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    fs::write(root.join("pid"), format!("{}\n", worker.id().unwrap())).unwrap();
    while read(root, &["daemon", "status"])["running"] != true {
        sleep(Duration::from_millis(20)).await;
    }
    worker
}

#[tokio::test]
async fn pinned_launch_does_not_follow_opt_even_if_it_starts_on_the_same_file() {
    let home = fixture();
    let root = home.path();
    let mut pinned = Command::new(root.join("Cellar/cstm/1/bin/cstm"));
    pinned.env_clear().env("HOME", root).env("PATH", root);
    timeout(Duration::from_secs(12), async {
        let mut worker = launch(root, pinned, true).await;
        let doctor = read(root, &["doctor"]);
        assert_eq!(doctor["daemon_binary_matches"], true);
        assert_eq!(doctor["daemon_auto_update"], false);
        assert!(
            doctor["daemon_auto_update_error"]
                .as_str()
                .unwrap()
                .contains("launch path")
        );
        let result = command(root).arg("doctor").output().unwrap();
        assert!(String::from_utf8_lossy(&result.stdout).contains("Automatic updates are paused"));
        install(root, "2");
        sleep(Duration::from_secs(5)).await;
        assert!(worker.try_wait().unwrap().is_none());
        read(root, &["daemon", "stop"]);
        assert!(worker.wait().await.unwrap().success());
    })
    .await
    .unwrap();
}

#[test]
fn rejected_defaults_leave_no_registration_or_integrations_and_keep_concurrent_edits() {
    let home = fixture();
    let root = home.path();
    for directive in [
        "ExecStart=/bin/true",
        "Environment=CSTM_SERVICE_EXECUTABLE=/other",
        "Environment=CODEX_HOME=/other",
        "RestartForceExitStatus=",
    ] {
        fs::write(root.join(COMMON), format!("[Service]\n{directive}\n")).unwrap();
        let result = command(root).args(SETUP).output().unwrap();
        assert!(!result.status.success(), "{directive}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("overridden"));
        for f in [UNIT, ".agents", ".gemini", ".local/state/cstm/setup.json"] {
            assert!(!root.join(f).exists(), "unexpected {f}");
        }
    }
    let result = command(root)
        .env("EDIT", "yes")
        .args(SETUP)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(
        fs::read_to_string(root.join(UNIT))
            .unwrap()
            .ends_with("# edited\n")
    );
    assert!(
        !fs::read_to_string(root.join("log"))
            .unwrap()
            .contains("enable")
    );
}

#[tokio::test]
async fn uninstall_only_disables_the_registered_service() {
    let home = fixture();
    let root = home.path();
    let unit = root.join(UNIT);
    let other = root.join("other.service");
    let path = root.join(STATE).join("setup.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::set_permissions(root.join(STATE), fs::Permissions::from_mode(0o700)).unwrap();
    let text = legacy_unit(root);
    fs::write(&unit, &text).unwrap();
    fs::write(&other, &text).unwrap();
    fs::write(
        &path,
        json!({"unit":text, "locations":{"unit":unit}}).to_string(),
    )
    .unwrap();
    for (key, value) in [
        ("FRAGMENT", other.to_str().unwrap()),
        ("STALE", "yes"),
        ("OVERRIDE", "/unknown/cstm.service.d/custom.conf"),
    ] {
        let out = command(root)
            .env(key, value)
            .args(["uninstall", "--json-output"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(result["preserved_modified"], json!(["unit"]));
        assert_eq!(fs::read_to_string(&unit).unwrap(), text);
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap()["unit"],
            text
        );
    }
    fs::write(root.join("pid"), "12345\n").unwrap();
    assert_eq!(
        read(root, &["uninstall"])["preserved_modified"],
        json!(["unit"])
    );
    let log = fs::read_to_string(root.join("log")).unwrap();
    assert!(!log.contains("disable") && !log.contains("daemon-reload"));
    let mut worker = timeout(Duration::from_secs(5), start(root, false))
        .await
        .unwrap();
    assert_eq!(read(root, &["uninstall"])["unregistered"], json!(["unit"]));
    assert!(
        timeout(Duration::from_secs(5), worker.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    assert!(!unit.exists());
    assert!(other.exists());
    assert!(
        fs::read_to_string(root.join("log"))
            .unwrap()
            .contains("disable --now cstm.service")
    );
}

#[tokio::test]
async fn only_the_verified_service_follows_upgrades_after_one_setup() {
    let home = fixture();
    let root = home.path();
    let unit = root.join(UNIT);
    let path = root.join(STATE).join("setup.json");
    let legacy = legacy_unit(root);
    fs::create_dir_all(unit.parent().unwrap()).unwrap();
    fs::write(&unit, &legacy).unwrap();
    timeout(Duration::from_secs(30), async {
        let mut old = start(root, false).await;
        let manifest = json!({"unit":legacy, "locations":{"unit":unit}});
        fs::write(&path, manifest.to_string()).unwrap();
        // Logging in after an upgrade can run a new binary under a legacy unit.
        let out = command(root).arg("doctor").output().unwrap();
        assert!(
            String::from_utf8(out.stdout)
                .unwrap()
                .contains("service needs setup")
        );
        install(root, "2");
        fs::remove_dir_all(root.join("Cellar/cstm/1")).unwrap();
        // A worker launched without the service marker must stay up, even
        // after a full replacement detection interval and Homebrew cleanup.
        sleep(Duration::from_secs(5)).await;
        assert!(old.try_wait().unwrap().is_none());
        let doctor = read(root, &["doctor"]);
        assert_eq!(doctor["daemon_version"], doctor["version"]);
        assert_eq!(doctor["daemon_binary_matches"], false);
        assert_eq!(doctor["codex"]["worker_matches"], true);
        let out = command(root).arg("doctor").output().unwrap();
        assert!(String::from_utf8(out.stdout).unwrap().contains("--service"));

        // A matching file alone cannot authorize restarting a manual worker.
        fs::write(root.join("pid"), "0\n").unwrap();
        let standalone = command(root).args(SETUP).output().unwrap();
        assert!(!standalone.status.success());
        assert!(String::from_utf8_lossy(&standalone.stderr).contains("standalone"));
        assert_eq!(fs::read_to_string(&unit).unwrap(), legacy);
        fs::write(root.join("pid"), format!("{}\n", old.id().unwrap())).unwrap();
        let overridden = command(root)
            .env("OVERRIDE", root.join("cstm.service.d/custom.conf"))
            .args(SETUP)
            .output()
            .unwrap();
        assert!(!overridden.status.success());
        assert!(String::from_utf8_lossy(&overridden.stderr).contains("overridden"));
        let other_profile = command(root)
            .env("CODEX_HOME", root.join("other-profile"))
            .args(SETUP)
            .output()
            .unwrap();
        assert!(!other_profile.status.success());
        fs::write(&unit, format!("{legacy}# edited\n")).unwrap();
        let out = command(root).arg("doctor").output().unwrap();
        assert!(out.status.success());
        assert!(!String::from_utf8(out.stdout).unwrap().contains("--service"));
        assert!(!command(root).args(SETUP).output().unwrap().status.success());
        assert_eq!(
            fs::read_to_string(&unit).unwrap(),
            format!("{legacy}# edited\n")
        );
        assert!(!root.join(".agents").exists());
        fs::write(&unit, &legacy).unwrap();

        // A failed reload during migration must restore both the previous
        // unit and its original record, leaving the live worker untouched.
        let failed = command(root)
            .env("REJECT_RELOAD", "1")
            .args(SETUP)
            .output()
            .unwrap();
        assert!(!failed.status.success());
        assert!(root.join("reloaded").is_file());
        assert_eq!(fs::read_to_string(&unit).unwrap(), legacy);
        assert_eq!(fs::read_to_string(&path).unwrap(), manifest.to_string());
        assert!(!root.join(".agents").exists());
        assert!(old.try_wait().unwrap().is_none());

        let setup = tokio::process::Command::from(command(root))
            .args(SETUP)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        // The stub stops only this socket. Keep process ownership in the
        // test so a failure cannot orphan a daemon in the user's session.
        assert!(old.wait().await.unwrap().success());
        let updated = fs::read_to_string(&unit).unwrap();
        assert!(updated.contains(&format!(
            "Environment=\"CSTM_SERVICE_EXECUTABLE={}\"",
            binary(root).display()
        )));
        assert!(updated.contains("SuccessExitStatus=75\nRestartForceExitStatus=75\n"));
        let state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(state["unit"], updated);
        let mut new = start(root, true).await;
        let result = setup.wait_with_output().await.unwrap();
        assert!(result.status.success(), "{result:?}");
        read(root, SETUP);
        let doctor = read(root, &["doctor"]);
        assert_eq!(doctor["daemon_binary_matches"], true);
        assert_eq!(doctor["daemon_auto_update"], true);
        assert_eq!(doctor["systemd"]["managed_worker"], true);
        let log = fs::read_to_string(root.join("log")).unwrap();
        assert_eq!(log.matches("try-restart").count(), 1);

        // The next replacement needs no CLI call. A missing link and a
        // runnable but unrelated program must both leave delivery available.
        let link = root.join("opt/cstm");
        fs::remove_file(&link).unwrap();
        sleep(Duration::from_millis(2200)).await;
        let broken = root.join("broken/bin");
        fs::create_dir_all(&broken).unwrap();
        fs::write(
            broken.join("cstm"),
            "#!/bin/sh\n: > \"$0.tried\"\necho wrong-program\n",
        )
        .unwrap();
        fs::set_permissions(broken.join("cstm"), fs::Permissions::from_mode(0o700)).unwrap();
        symlink(root.join("broken"), &link).unwrap();
        while !broken.join("cstm.tried").exists() {
            sleep(Duration::from_millis(50)).await;
        }
        assert!(new.try_wait().unwrap().is_none());
        install(root, "3");
        assert_eq!(new.wait().await.unwrap().code(), Some(75));
        assert_eq!(read(root, &["daemon", "status"])["running"], false);
        assert_eq!(fs::read_to_string(root.join("log")).unwrap(), log);
    })
    .await
    .unwrap();
}
