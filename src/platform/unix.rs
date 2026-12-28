use anyhow::{Context, Result, bail, ensure};
use std::{
    env, fs, io,
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        process::CommandExt,
    },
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
    #[cfg(target_os = "linux")]
    cmd.env_remove(super::managed::EXECUTABLE);
    cmd.process_group(0);
}

pub fn executable_id(path: &Path) -> Result<String> {
    let file = fs::metadata(path)?;
    ensure!(file.is_file(), "expected a regular executable");
    Ok(format!("{}:{}", file.dev(), file.ino()))
}

#[cfg(target_os = "linux")]
pub fn process_binary(pid: u32) -> Result<String> {
    executable_id(Path::new(&format!("/proc/{pid}/exe")))
}

pub async fn daemon_peer(dir: &Path) -> Result<Option<super::DaemonPeer>> {
    match UnixStream::connect(dir.join("control.sock")).await {
        Ok(stream) => Ok(Some(super::DaemonPeer {
            pid: stream
                .peer_cred()?
                .pid()
                .and_then(|pid| u32::try_from(pid).ok()),
        })),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(None)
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

pub struct Control {
    listener: UnixListener,
    path: PathBuf,
    term: tokio::signal::unix::Signal,
    client: Option<UnixStream>,
}

impl Control {
    pub fn bind(dir: &Path) -> Result<Self> {
        let path = dir.join("control.sock");
        if path.exists() {
            fs::remove_file(&path)?;
        }
        Ok(Self {
            listener: UnixListener::bind(&path)?,
            path,
            term: signal(SignalKind::terminate())?,
            client: None,
        })
    }

    pub async fn wait_for_stop(&mut self) -> Result<()> {
        loop {
            tokio::select! {
                biased;
                _ = self.term.recv() => return Ok(()),
                _ = tokio::signal::ctrl_c() => return Ok(()),
                conn = self.listener.accept() => {
                    let (mut stream, _) = conn?;
                    if matches!(timeout(Duration::from_secs(1), stream.read_u8()).await, Ok(Ok(b'q'))) {
                        // Keep the stop connection open until the socket is gone.
                        self.client = Some(stream);
                        return Ok(());
                    }
                }
            }
        }
    }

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
