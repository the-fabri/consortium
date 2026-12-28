//! A running systemd user service follows the stable ExecStart path.
//! Only the service manager starts a new daemon.
use super::executable_id;
use std::{
    future::pending,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    process::Command,
    time::{Instant, sleep, timeout},
};

#[cfg(target_os = "linux")]
pub const EXECUTABLE: &str = "CSTM_SERVICE_EXECUTABLE";
pub const REPLACED: u8 = 75;

/// Establish the baseline once, before announcing readiness. An override can
/// change ExecStart without clearing the environment from the original unit.
#[derive(Default)]
pub struct Monitor {
    baseline: Option<(PathBuf, String)>,
    pub warning: Option<&'static str>,
}

impl Monitor {
    #[cfg(not(target_os = "linux"))]
    pub fn detect() -> Self {
        Self::default()
    }

    #[cfg(target_os = "linux")]
    pub fn detect() -> Self {
        use std::env;
        let Some(path) = env::var_os(EXECUTABLE).map(PathBuf::from) else {
            return Self::default();
        };
        // systemd >= 248 identifies its direct child. Older managers set the
        // invocation ID only. Never infer management from a Homebrew path.
        let direct = match env::var_os("SYSTEMD_EXEC_PID") {
            Some(pid) => pid.to_str().and_then(|s| s.parse().ok()) == Some(std::process::id()),
            None => env::var_os("INVOCATION_ID").is_some_and(|s| !s.is_empty()),
        };
        if !direct {
            return Self::default();
        }
        // Compare the launch name as well as the file. A pinned keg and opt
        // may refer to the same inode today but diverge on the next upgrade.
        if path.is_absolute()
            && env::args_os().next().as_deref() == Some(path.as_os_str())
            && let Ok(running) = super::current_binary()
            && executable_id(&path).is_ok_and(|id| id == running)
        {
            Self {
                baseline: Some((path, running)),
                warning: None,
            }
        } else {
            Self {
                baseline: None,
                warning: Some(
                    "Cannot verify the service launch path. Automatic updates are paused.",
                ),
            }
        }
    }

    pub fn enabled(&self) -> bool {
        self.baseline.is_some()
    }

    pub async fn replacement(&self) -> Candidate<'_> {
        let Some((path, running)) = &self.baseline else {
            return pending().await;
        };
        let mut failed: Option<(String, Instant)> = None;
        loop {
            sleep(Duration::from_secs(2)).await;
            let Ok(id) = executable_id(path) else {
                continue;
            };
            if id == *running
                || failed
                    .as_ref()
                    .is_some_and(|(last, at)| *last == id && at.elapsed() < Duration::from_secs(60))
            {
                continue;
            }
            // The opt link can disappear or move more than once during an upgrade.
            let candidate = Candidate { path, id };
            sleep(Duration::from_secs(2)).await;
            if candidate.ready().await {
                eprintln!("cstm: executable replaced, finishing active work before restart");
                return candidate;
            }
            if candidate.matches() {
                if failed
                    .as_ref()
                    .is_none_or(|(last, _)| *last != candidate.id)
                {
                    eprintln!(
                        "cstm: replacement failed the version check, keeping the current worker"
                    );
                }
                failed = Some((candidate.id, Instant::now()));
            }
        }
    }
}

pub struct Candidate<'a> {
    path: &'a Path,
    id: String,
}

impl Candidate<'_> {
    fn matches(&self) -> bool {
        executable_id(self.path).is_ok_and(|id| id == self.id)
    }

    /// A probe may race an unlink, a permission change or a second upgrade.
    pub async fn ready(&self) -> bool {
        if !self.matches() {
            return false;
        }
        let mut command = Command::new(self.path);
        command
            .arg("--version")
            .env_clear()
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        matches!(timeout(Duration::from_secs(3), command.output()).await,
            Ok(Ok(output)) if output.status.success() && output.stdout.starts_with(b"cstm "))
            && self.matches()
    }
}
