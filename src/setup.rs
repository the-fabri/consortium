mod claude;
use crate::{Harness, codex, home, state_path};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use tokio::{net::UnixStream, time::timeout};

const SKILL: &str = include_str!("../skills/consortium/SKILL.md");
const UNIT: &str = "cstm.service";

struct Paths {
    skill: PathBuf,
    claude: PathBuf,
    hooks: PathBuf,
    unit: PathBuf,
    exe: String,
}
impl Paths {
    fn get() -> Result<Self> {
        let user = PathBuf::from(env::var_os("HOME").context("missing HOME")?);
        let config = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or(user.join(".config"));
        let exe = env::current_exe()?
            .into_os_string()
            .into_string()
            .map_err(|_| anyhow::anyhow!("expected UTF-8 executable path"))?;
        ensure!(!exe.chars().any(char::is_control), "invalid binary path");
        Ok(Self {
            claude: env::var_os("CLAUDE_CONFIG_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| user.join(".claude")),
            skill: user.join(".agents/skills/consortium/SKILL.md"),
            hooks: user.join(".gemini/config/hooks.json"),
            unit: config.join("systemd/user").join(UNIT),
            exe,
        })
    }
    fn quoted_exe(&self) -> String {
        format!("'{}'", self.exe.replace('\'', "'\"'\"'"))
    }
    fn claude_hooks(&self) -> Value {
        crate::claude::hooks(&self.quoted_exe())
    }
    fn claude_skill(&self) -> PathBuf {
        self.claude.join("skills/consortium/SKILL.md")
    }
    fn group(&self) -> Value {
        crate::agy::hook_group(&self.quoted_exe())
    }
    fn service(&self) -> String {
        let quoted = json!(self.exe.replace('%', "%%").replace('$', "$$"));
        format!(
            "[Unit]\nDescription=Consortium local Codex delivery\n\n[Service]\nExecStart={quoted} daemon run\nRestart=on-failure\nRestartSec=5\nUMask=0077\n\n[Install]\nWantedBy=default.target\n"
        )
    }
}

fn read(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(meta) => {
            ensure!(
                meta.is_file(),
                "expected a regular file at {}",
                path.display()
            );
            Ok(Some(fs::read_to_string(path)?))
        }
    }
}
fn object(text: Option<&str>) -> Result<Value> {
    let value: Value = serde_json::from_str(text.unwrap_or("{}"))?;
    ensure!(value.is_object(), "expected JSON object");
    Ok(value)
}
fn write(path: &Path, old: Option<&str>, new: &str) -> Result<()> {
    let parent = path.parent().context("missing parent")?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    if let Ok(meta) = path.metadata() {
        file.as_file().set_permissions(meta.permissions())?;
    }
    file.write_all(new.as_bytes())?;
    file.as_file().sync_all()?;
    ensure!(
        read(path)?.as_deref() == old,
        "{} changed during setup",
        path.display()
    );
    if old.is_some() {
        file.persist(path)?;
    } else {
        file.persist_noclobber(path)?;
    }
    Ok(())
}
fn save(path: &Path, state: &Value) -> Result<()> {
    write(
        path,
        read(path)?.as_deref(),
        &serde_json::to_string_pretty(state)?,
    )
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
fn mcp() -> Result<Option<Value>> {
    let output = Command::new("codex")
        .args(["mcp", "get", "consortium", "--json"])
        .output()
        .context("cannot run codex mcp get")?;
    if output.status.success() {
        return Ok(Some(serde_json::from_slice(&output.stdout)?));
    }
    let err = String::from_utf8_lossy(&output.stderr);
    if err.contains("No MCP server named") {
        return Ok(None);
    }
    bail!("cannot inspect Codex MCP registration: {err}")
}
fn matches_mcp(v: &Value, exe: &str) -> bool {
    v["enabled"] == true
        && v["transport"]["type"] == "stdio"
        && v["transport"]["command"] == exe
        && v["transport"]["args"] == json!(["mcp"])
}
fn codex_change(args: &[&str]) -> Result<()> {
    let result = Command::new("codex").arg("mcp").args(args).output()?;
    ensure!(
        result.status.success(),
        "codex mcp: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(())
}

fn managed() -> Result<(fs::File, PathBuf, Value)> {
    let dir = home()?;
    let lock = fs::File::create(dir.join("setup.lock"))?;
    lock.try_lock().context("another setup is running")?;
    let path = dir.join("setup.json");
    let state = object(read(&path)?.as_deref())?;
    Ok((lock, path, state))
}

pub fn apply(harness: Option<Harness>, service: bool) -> Result<Value> {
    let paths = Paths::get()?;
    let (_lock, manifest, mut state) = managed()?;
    let skill = read(&paths.skill)?;
    let agy = matches!(harness, None | Some(Harness::Agy));
    let codex = matches!(harness, None | Some(Harness::Codex));
    let claude = matches!(harness, None | Some(Harness::Claude));
    let claude_plan = claude.then(|| claude::plan(&paths, &state)).transpose()?;
    ensure!(
        skill.is_none()
            || skill.as_deref() == Some(SKILL)
            || state["skill"].as_str() == skill.as_deref(),
        "existing skill differs; kept {}",
        paths.skill.display()
    );
    let mut add_mcp = false;
    if codex {
        match mcp()? {
            Some(v) => ensure!(
                matches_mcp(&v, &paths.exe),
                "existing consortium MCP entry differs"
            ),
            None => add_mcp = true,
        }
    }
    let mut hooks = None;
    if agy {
        let raw = read(&paths.hooks)?;
        let mut config = object(raw.as_deref())?;
        let group = paths.group();
        if config.get("consortium") != Some(&group) {
            if let Some(current) = config.get("consortium") {
                let mut previous = group.clone();
                previous.as_object_mut().unwrap().remove("PreInvocation");
                ensure!(
                    current == &previous && state.get("hooks") == Some(current),
                    "existing consortium hook differs"
                );
            }
            config["consortium"] = group;
            hooks = Some((raw, serde_json::to_string_pretty(&config)? + "\n"));
        }
    }
    let unit = paths.service();
    if service {
        ensure!(
            env::var_os("CSTM_HOME").is_none(),
            "configure the service from the default state directory"
        );
        let current = read(&paths.unit)?;
        if let Some(value) = current {
            ensure!(
                value == unit && state["unit"] == value,
                "existing systemd unit is unmanaged or changed"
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
                std::os::unix::net::UnixStream::connect(state_path()?.join("control.sock"))
                    .is_err(),
                "stop the standalone daemon before enabling systemd"
            );
        }
    }
    if skill.as_deref() != Some(SKILL) {
        write(&paths.skill, skill.as_deref(), SKILL)?;
        state["skill"] = json!(SKILL);
        save(&manifest, &state)?;
    }
    if let Some(plan) = claude_plan {
        plan.apply(&paths, &manifest, &mut state)?;
    }
    if add_mcp {
        codex_change(&["add", "consortium", "--", &paths.exe, "mcp"])?;
        let new = mcp()?.context("MCP registration missing")?;
        ensure!(
            matches_mcp(&new, &paths.exe),
            "MCP registration verification failed"
        );
        state["mcp"] = new;
        save(&manifest, &state)?;
    }
    if let Some((raw, updated)) = hooks {
        write(&paths.hooks, raw.as_deref(), &updated)?;
        if state.get("hooks").is_none() || raw.is_none() {
            state["created_hooks"] = json!(raw.is_none());
        }
        state["hooks"] = paths.group();
        save(&manifest, &state)?;
    }
    if service {
        if !paths.unit.exists() {
            write(&paths.unit, None, &unit)?;
            state["unit"] = json!(unit);
            save(&manifest, &state)?;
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
    }
    Ok(
        json!({"skill":paths.skill,"codex_mcp":codex,"agy_hooks":agy,"claude_hooks":claude,"service_requested":service}),
    )
}

pub fn uninstall() -> Result<Value> {
    let paths = Paths::get()?;
    let (_lock, manifest, mut state) = managed()?;
    let mut removed = Vec::new();
    let mut preserved = Vec::new();
    for key in [
        "unit",
        "mcp",
        "hooks",
        "claude_hooks",
        "claude_skill",
        "skill",
    ] {
        if state.get(key).is_none() {
            continue;
        }
        if key.starts_with("claude_") && state["claude_dir"] != json!(paths.claude) {
            preserved.push(key);
            continue;
        }
        let changed = match key {
            "claude_hooks" => claude::remove_hooks(&paths, &state[key])?,
            "mcp" => match mcp()? {
                None => false,
                Some(v) if state[key] == v => {
                    codex_change(&["remove", "consortium"])?;
                    false
                }
                _ => true,
            },
            "hooks" => {
                let raw = read(&paths.hooks)?;
                let mut config = object(raw.as_deref())?;
                match config.get("consortium") {
                    None => false,
                    Some(v) if v == &state[key] => {
                        let obj = config.as_object_mut().unwrap();
                        obj.remove("consortium");
                        if obj.is_empty() && state["created_hooks"] == true {
                            fs::remove_file(&paths.hooks)?;
                        } else {
                            write(
                                &paths.hooks,
                                raw.as_deref(),
                                &(serde_json::to_string_pretty(&config)? + "\n"),
                            )?;
                        }
                        false
                    }
                    _ => true,
                }
            }
            _ => {
                let claude_skill = paths.claude_skill();
                let file = if key == "claude_skill" {
                    &claude_skill
                } else if key == "unit" {
                    &paths.unit
                } else {
                    &paths.skill
                };
                match read(file)? {
                    None => false,
                    Some(text) if state[key] == text => {
                        if key == "unit" {
                            systemctl(&["disable", "--now", UNIT])?;
                        }
                        fs::remove_file(file)?;
                        if key == "unit" {
                            systemctl(&["daemon-reload"])?;
                        }
                        false
                    }
                    _ => true,
                }
            }
        };
        if changed {
            preserved.push(key)
        } else {
            state.as_object_mut().unwrap().remove(key);
            if state.get("claude_hooks").is_none() && state.get("claude_skill").is_none() {
                state.as_object_mut().unwrap().remove("claude_dir");
            }
            removed.push(key);
            save(&manifest, &state)?;
        }
    }
    Ok(json!({"unregistered":removed,"preserved_modified":preserved,"data_preserved":true}))
}

pub async fn doctor() -> Result<Value> {
    let p = Paths::get()?;
    let dir = state_path()?;
    let reachable = async |path: PathBuf| -> Result<()> {
        timeout(Duration::from_secs(2), UnixStream::connect(path)).await??;
        Ok(())
    };
    let daemon_error = reachable(dir.join("control.sock"))
        .await
        .err()
        .map(|e| e.to_string());
    let socket_error = match codex::socket() {
        Ok(path) => reachable(path).await,
        Err(e) => Err(e),
    }
    .err()
    .map(|e| e.to_string());
    let db = rusqlite::Connection::open_with_flags(
        dir.join("state.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .and_then(|db| db.query_row("SELECT count(*) FROM rooms", [], |r| r.get::<_, i64>(0)))
    .is_ok();
    let hooks = read(&p.hooks)
        .and_then(|s| object(s.as_deref()))
        .map(|v| v["consortium"] == p.group())
        .unwrap_or(false);
    let version = |name: &str| {
        Command::new(name)
            .arg("--version")
            .output()
            .ok()
            .filter(|r| r.status.success())
            .map(|r| String::from_utf8_lossy(&r.stdout).trim().to_string())
    };
    let service = |op: &str| {
        Command::new("systemctl")
            .args(["--user", op, UNIT])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let mut claude = claude::inspect(&p);
    claude["version"] = json!(version("claude"));
    Ok(json!({
        "claude":claude,
        "version":env!("CARGO_PKG_VERSION"),"binary":p.exe,"state":dir,
        "database_readable":db,"state_private":dir.metadata().is_ok_and(|m| m.permissions().mode()&0o077==0),
        "skill":read(&p.skill)?.as_deref()==Some(SKILL),
        "daemon_reachable":daemon_error.is_none(),"daemon_error":daemon_error,"systemd":{"active":service("is-active"),"enabled":service("is-enabled")},
        "codex":{"version":version("codex"),"mcp":mcp().ok().flatten().is_some_and(|v|matches_mcp(&v,&p.exe)),"socket_reachable":socket_error.is_none(),"socket_error":socket_error},
        "agy":{"version":version("agy"),"hooks":hooks}
    }))
}
