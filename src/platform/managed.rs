//! A running systemd user service follows the stable ExecStart path. The
//! service manager (never a second daemon spawned here) owns the restart.
use super::{current_binary, executable_id};
use std::{
    env,
    future::pending,
    path::{Path, PathBuf},
    process::{ExitCode, Stdio},
    time::Duration,
};
use tokio::{
    process::Command,
    time::{Instant, sleep, timeout},
};

pub const EXECUTABLE: &str = "CSTM_SERVICE_EXECUTABLE";
pub const REPLACED: u8 = 75;

pub fn executable() -> Option<PathBuf> {
    let path = PathBuf::from(env::var_os(EXECUTABLE)?);
    // systemd >= 248 identifies its direct child. Older managers set the
    // invocation ID only. Never infer management from a Homebrew path alone.
    let managed = match env::var_os("SYSTEMD_EXEC_PID") {
        Some(pid) => pid.to_str()?.parse::<u32>().ok()? == std::process::id(),
        None => env::var_os("INVOCATION_ID").is_some(),
    };
    (managed && path.is_absolute()).then_some(path)
}

async fn runnable(path: &Path) -> bool {
    let mut command = Command::new(path);
    command
        .arg("--version")
        .env_clear()
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    matches!(timeout(Duration::from_secs(3), command.output()).await,
        Ok(Ok(output)) if output.status.success() && output.stdout.starts_with(b"cstm "))
}

pub async fn replacement() -> ExitCode {
    let (Some(path), Ok(running)) = (executable(), current_binary()) else {
        return pending().await;
    };
    let mut failed: Option<(String, Instant)> = None;
    loop {
        sleep(Duration::from_secs(2)).await;
        let Ok(candidate) = executable_id(&path) else {
            continue;
        };
        if candidate == running {
            continue;
        }
        // A broken installation should not start a process on every poll.
        // A different replacement can still be picked up immediately.
        if failed
            .as_ref()
            .is_some_and(|(id, at)| *id == candidate && at.elapsed() < Duration::from_secs(60))
        {
            continue;
        }
        // The opt link can disappear or move more than once during an upgrade.
        // Keep serving until the same replacement is stable and can start.
        sleep(Duration::from_secs(2)).await;
        if executable_id(&path).ok().as_ref() != Some(&candidate) {
            continue;
        }
        if !runnable(&path).await {
            if failed.as_ref().is_none_or(|(id, _)| *id != candidate) {
                eprintln!("cstm: replacement failed the version check, keeping the current worker");
            }
            failed = Some((candidate, Instant::now()));
        } else if executable_id(&path).ok().as_ref() == Some(&candidate) {
            eprintln!("cstm: executable replaced, finishing active work before restart");
            return ExitCode::from(REPLACED);
        }
    }
}
