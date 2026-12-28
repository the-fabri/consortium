use super::*;
const UNIT: &str = "cstm.service";

impl Paths {
    fn service(&self) -> Result<String> {
        let quoted = json!(self.exe.replace('%', "%%").replace('$', "$$"));
        let profile = codex::profile()?;
        let mut environment = String::new();
        if profile != platform::user_home()?.join(".codex") {
            let profile = profile.to_str().context("expected UTF-8 CODEX_HOME")?;
            ensure!(
                Path::new(profile).is_absolute() && !profile.chars().any(char::is_control),
                "--service requires an absolute CODEX_HOME without control characters"
            );
            let value = json!(format!("CODEX_HOME={}", profile.replace('%', "%%")));
            environment = format!("Environment={value}\n");
        }
        Ok(format!(
            "[Unit]\nDescription=Consortium local Codex delivery\n\n[Service]\n{environment}ExecStart={quoted} daemon run\nRestart=on-failure\nRestartSec=5\nUMask=0077\n\n[Install]\nWantedBy=default.target\n"
        ))
    }
}
fn systemctl(args: &[&str]) -> Result<()> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "systemctl --user {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

pub(super) fn check(paths: &Paths, state: &Value) -> Result<()> {
    let unit = paths.service()?;
    ensure!(
        env::var_os("CSTM_HOME").is_none(),
        "configure the service from the default state directory"
    );
    let current = read(&paths.unit)?;
    if let Some(value) = current {
        ensure!(
            value == unit && state["unit"] == value,
            "existing systemd unit is unmanaged, changed or uses a different profile. Inspect cstm.service before changing it"
        );
    } else {
        let status = Command::new("systemctl")
            .args(["--user", "show", UNIT, "-p", "LoadState", "--value"])
            .output()?;
        ensure!(
            String::from_utf8_lossy(&status.stdout).trim() == "not-found",
            "user bus unavailable or service already exists"
        );
        ensure!(
            std::os::unix::net::UnixStream::connect(state_path()?.join("control.sock")).is_err(),
            "stop the standalone daemon before enabling systemd"
        );
    }

    Ok(())
}

pub(super) fn enable(paths: &Paths, manifest: &Path, state: &mut Value) -> Result<()> {
    let unit = paths.service()?;
    if !paths.unit.exists() {
        write(&paths.unit, None, &unit)?;
        state["unit"] = json!(unit);
        paths.save_file(manifest, state, "unit")?;
    }
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "--now", UNIT])?;
    systemctl(&["is-active", UNIT])?;
    // A simple service can be active before the listener is bound.
    let socket = state_path()?.join("control.sock");
    for _ in 0..60 {
        if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    std::os::unix::net::UnixStream::connect(socket)
        .context("service started but control socket is unavailable; run cstm doctor")?;
    ensure!(
        crate::daemon::matches_codex(&state_path()?) != Some(false),
        "service started with different Codex connection settings. Check the service environment, restart it and run cstm doctor"
    );

    Ok(())
}

pub(super) fn remove(paths: &Paths, unit: &Value) -> Result<bool> {
    match read(&paths.unit)? {
        None => Ok(false),
        Some(text) if *unit == text => {
            systemctl(&["disable", "--now", UNIT])?;
            fs::remove_file(&paths.unit)?;
            systemctl(&["daemon-reload"])?;
            Ok(false)
        }
        _ => Ok(true),
    }
}

pub(super) fn status() -> Value {
    let service = |op: &str| {
        Command::new("systemctl")
            .args(["--user", op, UNIT])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    json!({"active":service("is-active"),"enabled":service("is-enabled")})
}
