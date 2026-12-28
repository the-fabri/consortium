//! Snapshot the binary and connection settings before announcing readiness.
//! Only consult this record for a live daemon. Legacy v0.3.0 wrote just
//! the 32-byte Codex connection key.
use crate::{codex, platform};
use anyhow::Result;
use serde_json::{Value, json};
use std::{fs, path::Path};

pub(super) fn publish(dir: &Path, updates: &platform::managed::Monitor) -> Result<()> {
    let record = json!({
        "pid": std::process::id(),
        "version": env!("CARGO_PKG_VERSION"),
        "binary": platform::current_binary().ok(),
        "auto_update": updates.enabled(),
        "auto_update_error": updates.warning,
        "codex": codex::connection_key(),
    });
    fs::write(dir.join("daemon.target"), record.to_string())?;
    Ok(())
}

#[derive(Default)]
pub(crate) struct Worker {
    #[cfg(target_os = "linux")]
    pub pid: Option<u32>,
    pub version: Option<String>,
    pub binary_matches: Option<bool>,
    pub auto_update: bool,
    pub auto_update_error: Option<String>,
    pub target_matches: Option<bool>,
}

pub(crate) async fn inspect(dir: &Path) -> Result<Option<Worker>> {
    let Some(peer) = platform::daemon_peer(dir).await? else {
        return Ok(None);
    };
    let data = fs::read(dir.join("daemon.target")).unwrap_or_default();
    let record = serde_json::from_slice::<Value>(&data)
        .ok()
        .filter(|v| peer.pid.is_none_or(|pid| v["pid"] == pid))
        .unwrap_or_default();
    let key = <[u8; 32]>::try_from(data.as_slice())
        .ok()
        .or_else(|| serde_json::from_value(record["codex"].clone()).ok());
    let version = record["version"].as_str().map(str::to_owned);
    let binary = record["binary"].as_str().map(str::to_owned);
    // On Linux the kernel can identify even a deleted Homebrew keg, and
    // workers too old to report a version. Never execute the peer's path.
    #[cfg(target_os = "linux")]
    let binary = peer
        .pid
        .and_then(|pid| platform::process_binary(pid).ok())
        .or(binary);
    let binary_matches = binary
        .zip(platform::current_binary().ok())
        .map(|(worker, cli)| worker == cli);
    Ok(Some(Worker {
        #[cfg(target_os = "linux")]
        pid: peer.pid,
        version,
        binary_matches,
        auto_update: record["auto_update"] == true,
        auto_update_error: record["auto_update_error"].as_str().map(str::to_owned),
        target_matches: key.zip(codex::connection_key()).map(|(a, b)| a == b),
    }))
}
