use anyhow::{Context, Result, bail, ensure};
use std::{
    env, fs, io,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    signal::unix::{SignalKind, signal},
    time::timeout,
};

// Homebrew removes old Cellar versions on upgrade. Only persist its stable
// opt link when it actually selects this executable, even for direct invocations.
pub fn homebrew_executable(exe: &Path) -> Option<PathBuf> {
    let real = exe.canonicalize().ok()?;
    if !real.ends_with("bin/cstm") {
        return None;
    }
    let rack = real.ancestors().nth(3)?;
    if !rack.ends_with("Cellar/cstm") {
        return None;
    }
    let stable = rack.parent()?.parent()?.join("opt/cstm/bin/cstm");
    (stable.canonicalize().ok()? == real).then_some(stable)
}

pub(super) fn default_state() -> Result<PathBuf> {
    Ok(match env::var_os("XDG_STATE_HOME") {
        Some(dir) => PathBuf::from(dir),
        None => super::user_home()?.join(".local/state"),
    }
    .join("cstm"))
}

pub fn private(dir: &Path) -> Result<bool> {
    let meta = dir.symlink_metadata()?;
    Ok(meta.is_dir() && meta.permissions().mode() & 0o077 == 0)
}

pub fn detach(cmd: &mut Command) {
    cmd.process_group(0);
}

pub async fn running(dir: &Path) -> Result<bool> {
    match UnixStream::connect(dir.join("control.sock")).await {
        Ok(_) => Ok(true),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(false)
        }
        Err(e) => Err(e.into()),
    }
}

pub async fn stop(dir: &Path) -> Result<()> {
    let mut stream = UnixStream::connect(dir.join("control.sock")).await?;
    stream.write_all(b"q").await?;
    // EOF alone also happens on a crash or a failed queue write.
    let reply = stream.read_u8().await.context(
        "daemon did not confirm a clean shutdown. Check daemon.log and delivery history",
    )?;
    ensure!(reply == b'+', "unexpected daemon shutdown response");
    Ok(())
}

pub struct Shutdown {
    listener: UnixListener,
    path: PathBuf,
    client: Option<UnixStream>,
}

pub async fn shutdown(dir: &Path) -> Result<Shutdown> {
    let path = dir.join("control.sock");
    if path.exists() {
        fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(&path)?;
    let mut term = signal(SignalKind::terminate())?;
    // Keep the stop connection open until the socket is gone.
    let client = loop {
        tokio::select! {
            _ = term.recv() => break None,
            _ = tokio::signal::ctrl_c() => break None,
            conn = listener.accept() => {
                let (mut stream, _) = conn?;
                if matches!(timeout(Duration::from_secs(1), stream.read_u8()).await, Ok(Ok(b'q'))) {
                    break Some(stream);
                }
            }
        }
    };
    Ok(Shutdown {
        listener,
        path,
        client,
    })
}

impl Shutdown {
    pub async fn finish(self, lock: fs::File) -> Result<()> {
        drop(self.listener);
        if let Err(e) = fs::remove_file(self.path)
            && e.kind() != io::ErrorKind::NotFound
        {
            bail!(e);
        }
        drop(lock);
        if let Some(mut client) = self.client {
            // A disconnected caller cannot undo a successful shutdown.
            let _ = client.write_all(b"+").await;
        }
        Ok(())
    }
}
