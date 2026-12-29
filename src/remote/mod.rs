//! A grant is scoped to one hosted consortium. A link registers one such
//! consortium in the local OS account. Neither is a session membership.
mod ack;
mod client;
mod host;
mod observe;
mod server;
mod sync;

pub use client::{connect, disconnect, route};
pub use host::{manual_mcp, revoke, settings, share, shares};
pub use server::serve;
pub(crate) use sync::sync_until;
pub use sync::{links, sync};

use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

fn random_key() -> Result<String> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("random source unavailable"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn valid_key(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn read_key(file: &Path) -> Result<String> {
    let meta = file
        .symlink_metadata()
        .context("cannot open credential file")?;
    ensure!(
        meta.is_file() && meta.len() <= 128,
        "expected a credential file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            meta.permissions().mode() & 0o077 == 0,
            "credential file must be private (0600)"
        );
    }
    #[cfg(windows)]
    ensure!(
        crate::platform::private_file(file)?,
        "credential file must be private"
    );
    let key = fs::read_to_string(file)?.trim().to_owned();
    ensure!(valid_key(&key), "invalid credential file");
    Ok(key)
}
