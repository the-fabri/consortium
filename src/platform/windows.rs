use anyhow::{Context, Result, bail, ensure};
use std::{
    env, fs,
    io::{self, Write},
    os::windows::{ffi::OsStrExt, fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    ptr::{addr_of_mut, null_mut},
    time::Duration,
};
use tokio::time::sleep;
use windows_sys::Win32::{
    Foundation::{CloseHandle, LocalFree},
    Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER,
        Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT},
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetTokenInformation, IsWellKnownSid,
        OWNER_SECURITY_INFORMATION, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser,
        WinBuiltinAdministratorsSid, WinLocalSystemSid,
    },
    System::{
        SystemServices::ACCESS_ALLOWED_ACE_TYPE,
        Threading::{
            CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, GetCurrentProcess, OpenProcessToken,
        },
    },
};

pub(super) fn default_state() -> Result<PathBuf> {
    Ok(PathBuf::from(env::var_os("LOCALAPPDATA").context("missing LOCALAPPDATA")?).join("cstm"))
}

// Only trust the current user, local administrators and SYSTEM. Do not change
// permissions on existing directories, including those selected via CSTM_HOME.
pub fn private(dir: &Path) -> Result<bool> {
    let meta = dir.symlink_metadata()?;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Ok(false);
    }
    private_file(dir)
}

pub fn private_file(dir: &Path) -> Result<bool> {
    let path: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut token = null_mut();
    // TOKEN_USER and its SID are returned together. Keep the aligned buffer alive
    // until all comparisons are finished. GetNamedSecurityInfoW owns one allocation.
    let mut buffer = [0usize; 32];
    let mut len = 0;
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error().into());
        }
        let ok = GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut len,
        );
        let error = io::Error::last_os_error();
        CloseHandle(token);
        if ok == 0 {
            return Err(error.into());
        }
        let user = (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let trusted = |sid: PSID| {
            !sid.is_null()
                && (EqualSid(sid, user) != 0
                    || IsWellKnownSid(sid, WinLocalSystemSid) != 0
                    || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0)
        };
        let (mut owner, mut acl, mut descriptor) = (null_mut(), null_mut(), null_mut());
        let status = GetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut descriptor,
        );
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32).into());
        }
        // Fail closed for null DACLs and unfamiliar ACE layouts.
        let private = trusted(owner)
            && !acl.is_null()
            && (0..u32::from((*acl).AceCount)).all(|i| {
                let mut entry = null_mut();
                if GetAce(acl, i, &mut entry) == 0
                    || u32::from((*entry.cast::<ACE_HEADER>()).AceType) != ACCESS_ALLOWED_ACE_TYPE
                {
                    return false;
                }
                let ace = entry.cast::<ACCESS_ALLOWED_ACE>();
                trusted(addr_of_mut!((*ace).SidStart).cast())
            });
        LocalFree(descriptor);
        Ok(private)
    }
}

pub fn detach(cmd: &mut Command) {
    cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
}

pub fn executable_id(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    io::copy(&mut fs::File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

// A second lock indicates readiness only after the worker opened the database.
// The OS releases it on exit, including crashes. No TCP control port is needed.
pub async fn daemon_peer(dir: &Path) -> Result<Option<super::DaemonPeer>> {
    let file = match fs::File::open(dir.join("daemon.ready")) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(None),
        Err(fs::TryLockError::WouldBlock) => Ok(Some(super::DaemonPeer { pid: None })),
        Err(e) => Err(e.into()),
    }
}

fn clear_stop(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

pub struct Control {
    ready: fs::File,
    stop: PathBuf,
}

impl Control {
    pub fn bind(dir: &Path) -> Result<Self> {
        let stop = dir.join("daemon.stop");
        clear_stop(&stop)?;
        let ready = fs::File::create(dir.join("daemon.ready"))?;
        ready.try_lock()?;
        Ok(Self { ready, stop })
    }

    pub async fn wait_for_stop(&mut self) -> Result<()> {
        loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => return Ok(()),
                _ = sleep(Duration::from_millis(100)) => if self.stop.try_exists()? { return Ok(()); }
            }
        }
    }

    pub async fn finish(self, lock: fs::File) -> Result<()> {
        if self.stop.try_exists()? {
            fs::rename(&self.stop, self.stop.with_file_name("daemon.stopped"))?;
        }
        drop(lock);
        drop(self.ready);
        Ok(())
    }
}

pub async fn stop(dir: &Path) -> Result<()> {
    ensure!(super::running(dir).await?, "daemon is not running");
    // A crash releases the readiness lock too. Require the daemon to
    // return this particular request only after its last successful write.
    let request = uuid::Uuid::new_v4().to_string();
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(request.as_bytes())?;
    file.persist_noclobber(dir.join("daemon.stop"))
        .context("another stop is in progress")?;
    // Allow an in-flight network request to reach its ten second timeout.
    for _ in 0..400 {
        sleep(Duration::from_millis(50)).await;
        if !super::running(dir).await? {
            ensure!(
                fs::read_to_string(dir.join("daemon.stopped")).is_ok_and(|value| value == request),
                "daemon did not confirm a clean shutdown. Check daemon.log and delivery history"
            );
            return Ok(());
        }
    }
    bail!("daemon shutdown timed out")
}
