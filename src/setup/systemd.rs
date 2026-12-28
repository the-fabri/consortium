use super::*;
use crate::platform::managed::{EXECUTABLE, REPLACED};
const UNIT: &str = "cstm.service";

impl Paths {
    fn service(&self, auto_update: bool) -> Result<String> {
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
        // Keep the exact v0.3.0 template available for a verified, one-time
        // conversion. Do not adopt a unit just because its name matches.
        if auto_update {
            let value = json!(format!("{EXECUTABLE}={}", self.exe.replace('%', "%%")));
            environment.push_str(&format!(
                "Environment={value}\nSuccessExitStatus={REPLACED}\nRestartForceExitStatus={REPLACED}\n"
            ));
        }
        Ok(format!(
            "[Unit]\nDescription=Consortium local Codex delivery\n\n[Service]\n{environment}ExecStart={quoted} daemon run\nRestart=on-failure\nRestartSec=5\nUMask=0077\n\n[Install]\nWantedBy=default.target\n"
        ))
    }
}
fn systemctl(args: &[&str]) -> Result<String> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "systemctl --user {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

// A distribution may apply defaults to every service. Only accept simple,
// inspectable settings that leave the command, profile and restart contract
// intact. Never adopt a cstm.service.d override or guess at continuations.
fn shared_defaults(path: &str) -> bool {
    let path = Path::new(path);
    if !path.is_absolute() || !path.parent().is_some_and(|p| p.ends_with("service.d")) {
        return false;
    }
    let Ok(Some(text)) = read(path) else {
        return false;
    };
    text.lines().all(|line| {
        let line = line.trim();
        line.is_empty()
            || line.starts_with(['#', ';'])
            || line == "[Service]"
            || (!line.ends_with('\\')
                && line.split_once('=').is_some_and(|(key, _)| {
                    matches!(
                        key.trim(),
                        "TimeoutStartFailureMode"
                            | "TimeoutStopFailureMode"
                            | "TimeoutAbortSec"
                            | "TimeoutStartSec"
                            | "TimeoutStopSec"
                            | "TimeoutSec"
                            | "CPUAccounting"
                            | "MemoryAccounting"
                            | "IOAccounting"
                            | "IPAccounting"
                            | "TasksAccounting"
                    )
                }))
    })
}

// Check the manager's view as well as the install record on disk, including
// before uninstalling. A name alone cannot identify the unit to stop.
fn loaded_pid(paths: &Paths) -> Result<u32> {
    let info = systemctl(&[
        "show",
        UNIT,
        "-p",
        "LoadState,FragmentPath,DropInPaths,MainPID,NeedDaemonReload",
        "--all",
    ])?;
    let property = |key| {
        info.lines().find_map(|line| {
            line.split_once('=')
                .filter(|(k, _)| *k == key)
                .map(|(_, v)| v)
        })
    };
    ensure!(
        property("LoadState") == Some("loaded")
            && property("FragmentPath").and_then(|s| fs::canonicalize(s).ok())
                == Some(paths.unit.canonicalize()?)
            && property("NeedDaemonReload") != Some("yes")
            // systemctl quotes and escapes individual entries of a string array.
            && property("DropInPaths").and_then(shlex::split)
                .is_some_and(|paths| paths.iter().all(|path| shared_defaults(path))),
        "cstm.service is overridden, out of date or loaded from another location. Inspect it with systemctl --user cat cstm.service"
    );
    Ok(property("MainPID")
        .context("missing service PID")?
        .parse()?)
}

fn registered_pid(paths: &Paths, state: &Value, text: &str) -> Result<u32> {
    ensure!(
        state["unit"] == text
            && (state["locations"].get("unit").is_none()
                || state["locations"]["unit"] == paths.location("unit")?)
            && (text == paths.service(true)? || text == paths.service(false)?),
        "existing systemd unit is unmanaged, changed or uses a different profile. Inspect cstm.service before changing it"
    );
    loaded_pid(paths)
}

pub(super) struct Plan {
    previous: Option<String>,
    unit: String,
    pid: u32,
    restart: bool,
}

pub(super) async fn plan(paths: &Paths, state: &Value) -> Result<Plan> {
    ensure!(
        env::var_os("CSTM_HOME").is_none(),
        "configure the service from the default state directory"
    );
    let unit = paths.service(true)?;
    let previous = read(&paths.unit)?;
    let pid = if let Some(value) = &previous {
        registered_pid(paths, state, value)?
    } else {
        let status = Command::new("systemctl")
            .args(["--user", "show", UNIT, "-p", "LoadState", "--value"])
            .output()?;
        ensure!(
            String::from_utf8_lossy(&status.stdout).trim() == "not-found",
            "user bus unavailable or service already exists"
        );
        0
    };
    let worker = timeout(
        Duration::from_secs(2),
        crate::daemon::inspect(&state_path()?),
    )
    .await??;
    let restart = if let Some(worker) = worker {
        ensure!(
            pid != 0 && worker.pid == Some(pid),
            "the running daemon is not owned by cstm.service. Stop the standalone daemon before enabling systemd"
        );
        ensure!(
            worker.target_matches == Some(true),
            "cannot verify the running service's Codex connection settings. Check its environment and run cstm doctor"
        );
        // The v0.3.0 worker cannot detect its own replacement. On subsequent
        // calls leave a healthy worker and its outstanding deliveries alone.
        previous.as_ref() != Some(&unit)
            || !worker.auto_update
            || platform::process_binary(pid)? != platform::current_binary()?
    } else {
        ensure!(
            pid == 0,
            "the running service has no matching control socket. Run cstm doctor"
        );
        false
    };
    Ok(Plan {
        previous,
        unit,
        pid,
        restart,
    })
}

impl Plan {
    fn verify(&self, paths: &Paths) -> Result<()> {
        ensure!(
            read(&paths.unit)?.as_ref() == Some(&self.unit) && loaded_pid(paths)? == self.pid,
            "cstm.service changed during setup. Run cstm doctor"
        );
        Ok(())
    }

    // A fresh unit's drop-ins only become visible after daemon-reload. Check
    // them before changing integrations or committing the installation record.
    pub(super) fn install(&self, paths: &Paths, manifest: &Path, state: &mut Value) -> Result<()> {
        let changed = self.previous.as_ref() != Some(&self.unit);
        if changed {
            write(&paths.unit, self.previous.as_deref(), &self.unit)?;
        }
        let result = (|| {
            systemctl(&["daemon-reload"])?;
            self.verify(paths)?;
            if changed {
                state["unit"] = json!(self.unit);
                paths.save_file(manifest, state, "unit")?;
            }
            Ok(())
        })();
        if changed && let Err(error) = &result {
            self.restore(paths).with_context(|| {
                format!("{error:#}. Could not restore cstm.service. Inspect it before retrying")
            })?;
        }
        result
    }

    fn restore(&self, paths: &Paths) -> Result<()> {
        if let Some(original) = &self.previous {
            write(&paths.unit, Some(&self.unit), original)?;
        } else {
            ensure!(
                read(&paths.unit)?.as_ref() == Some(&self.unit),
                "kept a concurrent edit"
            );
            fs::remove_file(&paths.unit)?;
        }
        systemctl(&["daemon-reload"])?;
        Ok(())
    }

    pub(super) async fn enable(self, paths: &Paths) -> Result<()> {
        self.verify(paths)?;
        if self.pid == 0 {
            systemctl(&["enable", "--now", UNIT])?;
        } else {
            systemctl(&["enable", UNIT])?;
            if self.restart {
                self.verify(paths)?;
                systemctl(&["try-restart", UNIT])?;
            }
        }
        systemctl(&["is-active", UNIT])?;
        // With Type=simple, systemd can report active before the listener is
        // bound. Never take an unrelated worker's socket for a successful start.
        let dir = state_path()?;
        let worker = timeout(Duration::from_secs(5), async {
            loop {
                if let Some(worker) = crate::daemon::inspect(&dir).await? {
                    return Ok::<_, anyhow::Error>(worker);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .context("service control socket is unavailable. Run cstm doctor")??;
        let pid = loaded_pid(paths)?;
        ensure!(
            pid != 0
                && worker.pid == Some(pid)
                && worker.auto_update
                && worker.version.as_deref() == Some(env!("CARGO_PKG_VERSION"))
                && platform::process_binary(pid)? == platform::current_binary()?,
            "could not verify the updated cstm.service executable. Run cstm doctor"
        );
        ensure!(
            worker.target_matches == Some(true),
            "service started with different Codex connection settings. Check the service environment and run cstm doctor"
        );
        Ok(())
    }
}

pub(super) async fn remove(paths: &Paths, unit: &Value) -> Result<bool> {
    let Some(text) = read(&paths.unit)? else {
        return Ok(false);
    };
    if *unit != text {
        return Ok(true);
    }
    let Ok(pid) = loaded_pid(paths) else {
        return Ok(true);
    };
    if pid != 0 {
        let peer = timeout(
            Duration::from_secs(2),
            platform::daemon_peer(&state_path()?),
        )
        .await;
        if !matches!(peer, Ok(Ok(Some(peer))) if peer.pid == Some(pid)) {
            return Ok(true);
        }
    }
    systemctl(&["disable", "--now", UNIT])?;
    if read(&paths.unit)?.as_ref() != Some(&text) {
        return Ok(true);
    }
    fs::remove_file(&paths.unit)?;
    systemctl(&["daemon-reload"])?;
    Ok(false)
}

pub(super) fn status(paths: &Paths, dir: &Path, pid: Option<u32>) -> Value {
    let service = |op: &str| {
        Command::new("systemctl")
            .args(["--user", op, UNIT])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    // A login can start the new binary under the old unit. Report when
    // setup can fix this, without adopting a custom or unrelated service.
    let managed_worker = pid.and_then(|pid| {
        let text = read(&paths.unit).ok()??;
        let state = object(read(&dir.join("setup.json")).ok()?.as_deref()).ok()?;
        Some(registered_pid(paths, &state, &text).ok()? == pid)
    });
    json!({"active":service("is-active"),"enabled":service("is-enabled"),"managed_worker":managed_worker})
}
