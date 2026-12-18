//! Per-user storage and local worker control. No harness-specific delivery here.
#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

use anyhow::{Context, Result, ensure};
use std::{env, fs, path::PathBuf};

pub fn user_home() -> Result<PathBuf> {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let path = PathBuf::from(env::var_os(key).with_context(|| format!("missing {key}"))?);
    ensure!(path.is_absolute(), "{key} must be absolute");
    Ok(path)
}

pub fn state_path() -> Result<PathBuf> {
    let path = match env::var_os("CSTM_HOME") {
        Some(dir) => PathBuf::from(dir),
        None => default_state()?,
    };
    ensure!(path.is_absolute(), "state directory must be absolute");
    Ok(path)
}

pub fn home() -> Result<PathBuf> {
    let path = state_path()?;
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&path)?;
    ensure!(
        private(&path)?,
        "Use a private directory ({}) for {}",
        if cfg!(windows) {
            "current user, SYSTEM and administrators only"
        } else {
            "0700"
        },
        path.display()
    );
    Ok(path)
}
