mod claude;
#[cfg(target_os = "linux")]
mod systemd;
use crate::{Harness, codex, home, platform, state_path};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use tokio::time::timeout;

const SKILL: &str = include_str!("../skills/consortium/SKILL.md");

struct Paths {
    skill: PathBuf,
    claude: PathBuf,
    hooks: PathBuf,
    #[cfg(target_os = "linux")]
    unit: PathBuf,
    exe: String,
}
impl Paths {
    fn get() -> Result<Self> {
        let user = platform::user_home()?;
        #[cfg(target_os = "linux")]
        let config = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or(user.join(".config"));
        let exe = env::current_exe()?;
        #[cfg(unix)]
        let exe = platform::homebrew_executable(&exe).unwrap_or(exe);
        let exe = exe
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
            #[cfg(target_os = "linux")]
            unit: config.join("systemd/user/cstm.service"),
            exe,
        })
    }
    #[cfg(unix)]
    fn quoted_exe(&self) -> String {
        format!("'{}'", self.exe.replace('\'', "'\"'\"'"))
    }
    fn claude_hooks(&self) -> Value {
        #[cfg(unix)]
        return crate::claude::hooks(&self.quoted_exe());
        #[cfg(windows)]
        crate::claude::hooks(&self.exe)
    }
    fn claude_skill(&self) -> PathBuf {
        self.claude.join("skills/consortium/SKILL.md")
    }
    fn target(&self, key: &str) -> Option<PathBuf> {
        match key {
            "skill" => Some(self.skill.clone()),
            "hooks" => Some(self.hooks.clone()),
            "claude_skill" => Some(self.claude_skill()),
            "claude_hooks" => Some(self.claude.join("settings.json")),
            #[cfg(target_os = "linux")]
            "unit" => Some(self.unit.clone()),
            _ => None,
        }
    }

    // Resolve directory aliases, but never follow a file symlink. read()
    // rejects those. A missing target in a different home must not erase
    // the record needed to uninstall the original copy.
    fn location(&self, key: &str) -> Result<Value> {
        let file = self
            .target(key)
            .context("unsupported installation target")?;
        let parent = file.parent().context("missing parent")?;
        let dir = parent
            .ancestors()
            .find(|dir| dir.exists())
            .context("missing installation directory")?;
        let path = dir.canonicalize()?.join(file.strip_prefix(dir)?);
        Ok(serde_json::to_value(path)?)
    }

    fn save_file(&self, manifest: &Path, state: &mut Value, key: &str) -> Result<()> {
        state["locations"][key] = self.location(key)?;
        save(manifest, state)
    }
    fn group(&self) -> Value {
        #[cfg(unix)]
        return crate::agy::hook_group(&self.quoted_exe());
        #[cfg(windows)]
        crate::agy::hook_group(&format!("\"{}\"", self.exe))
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
fn profile_key(dir: &Path) -> Result<String> {
    dir.canonicalize()?
        .into_os_string()
        .into_string()
        .map_err(|_| anyhow::anyhow!("expected a UTF-8 Codex profile path"))
}

fn mcp(profile: &Path) -> Result<Option<Value>> {
    let output = Command::new("codex")
        .env("CODEX_HOME", profile)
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
fn codex_change(profile: &Path, args: &[&str]) -> Result<()> {
    let result = Command::new("codex")
        .env("CODEX_HOME", profile)
        .arg("mcp")
        .args(args)
        .output()?;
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
    ensure!(
        state["locations"].is_null() || state["locations"].is_object(),
        "invalid installation paths"
    );
    Ok((lock, path, state))
}

pub async fn apply(harness: Option<Harness>, service: bool) -> Result<Value> {
    ensure!(
        !service || cfg!(target_os = "linux"),
        "--service requires Linux with user systemd. Omit it and use cstm daemon start."
    );
    let paths = Paths::get()?;
    #[cfg(windows)]
    if matches!(harness, None | Some(Harness::Agy)) {
        ensure!(
            !paths.exe.contains(['%', '!']),
            "Antigravity hooks require a path without cmd.exe variable expansion"
        );
    }
    let (_lock, manifest, mut state) = managed()?;
    let skill = read(&paths.skill)?;
    let agy = matches!(harness, None | Some(Harness::Agy));
    let codex = matches!(harness, None | Some(Harness::Codex));
    let claude = matches!(harness, None | Some(Harness::Claude));
    let mut targets = vec!["skill"];
    if agy {
        targets.push("hooks");
    }
    if claude {
        targets.extend(["claude_hooks", "claude_skill"]);
    }
    if service {
        targets.push("unit");
    }
    for &key in &targets {
        if let Some(location) = state["locations"].get(key) {
            ensure!(
                *location == paths.location(key)?,
                "{key} is managed in another location. Use the original home and profile or a separate state directory"
            );
        }
    }
    let claude_plan = claude.then(|| claude::plan(&paths, &state)).transpose()?;
    ensure!(
        skill.is_none()
            || skill.as_deref() == Some(SKILL)
            || state["skill"].as_str() == skill.as_deref(),
        "existing skill differs; kept {}",
        paths.skill.display()
    );
    let mut add_mcp = None;
    if codex {
        let dir = codex::profile()?;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir)?;
        let profile = profile_key(&dir)?;
        match mcp(Path::new(&profile))? {
            Some(v) => ensure!(
                matches_mcp(&v, &paths.exe),
                "existing consortium MCP entry differs"
            ),
            None => {
                ensure!(
                    state["codex_profiles"].is_null() || state["codex_profiles"].is_object(),
                    "invalid Codex setup record"
                );
                add_mcp = Some(profile);
            }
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
    #[cfg(target_os = "linux")]
    let service_plan = if service {
        let plan = systemd::plan(&paths, &state).await?;
        plan.install(&paths, &manifest, &mut state)?;
        Some(plan)
    } else {
        None
    };
    if skill.as_deref() != Some(SKILL) {
        write(&paths.skill, skill.as_deref(), SKILL)?;
        state["skill"] = json!(SKILL);
        paths.save_file(&manifest, &mut state, "skill")?;
    }
    if let Some(plan) = claude_plan {
        plan.apply(&paths, &manifest, &mut state)?;
    }
    if let Some(profile) = add_mcp {
        let dir = Path::new(&profile);
        codex_change(dir, &["add", "consortium", "--", &paths.exe, "mcp"])?;
        let new = mcp(dir)?.context("MCP registration missing")?;
        ensure!(
            matches_mcp(&new, &paths.exe),
            "MCP registration verification failed"
        );
        state["codex_profiles"][profile] = new;
        save(&manifest, &state)?;
    }
    if let Some((raw, updated)) = hooks {
        write(&paths.hooks, raw.as_deref(), &updated)?;
        if state.get("hooks").is_none() || raw.is_none() {
            state["created_hooks"] = json!(raw.is_none());
        }
        state["hooks"] = paths.group();
        paths.save_file(&manifest, &mut state, "hooks")?;
    }
    #[cfg(target_os = "linux")]
    if let Some(plan) = service_plan {
        plan.enable(&paths).await.context("Service files are registered. Run cstm doctor to inspect the service or cstm uninstall to remove the registration")?;
    }
    // Only an explicit, validated setup in the original profile may bind
    // pathless records from an older installer. Never adopt unrecorded files.
    for key in targets {
        if state.get(key).is_some() && state["locations"].get(key).is_none() {
            paths.save_file(&manifest, &mut state, key)?;
        }
    }
    Ok(
        json!({"skill":paths.skill,"codex_mcp":codex,"agy_hooks":agy,"claude_hooks":claude,"service_requested":service}),
    )
}

pub async fn uninstall() -> Result<Value> {
    let paths = Paths::get()?;
    let (_lock, manifest, mut state) = managed()?;
    let mut removed = Vec::new();
    let mut preserved = Vec::new();
    // Never infer ownership from identical command lines in different profiles.
    // A pre-profile manifest cannot prove which registration it installed.
    let mut notes = Vec::new();
    if state.get("mcp").is_some() {
        notes.push("Kept the legacy Codex registration because its profile is unknown. Inspect it with codex mcp get consortium in the original profile.");
    }
    if let Some(profiles) = state.get_mut("codex_profiles") {
        let profiles = profiles
            .as_object_mut()
            .context("invalid Codex setup record")?;
        let current = profile_key(&codex::profile()?).ok();
        if profiles.keys().any(|key| Some(key) != current.as_ref()) {
            notes.push("Kept Codex registrations for other profiles. Run cstm uninstall with their original CODEX_HOME to remove them.");
        }
        if let Some(profile) = current
            && let Some(snapshot) = profiles.get(&profile)
        {
            let dir = Path::new(&profile);
            match mcp(dir)? {
                Some(current) if &current != snapshot => preserved.push("mcp"),
                entry => {
                    if entry.is_some() {
                        codex_change(dir, &["remove", "consortium"])?;
                    }
                    profiles.remove(&profile);
                    removed.push("mcp");
                }
            }
        }
        if profiles.is_empty() {
            state.as_object_mut().unwrap().remove("codex_profiles");
        }
        if !removed.is_empty() {
            save(&manifest, &state)?;
        }
    }
    let mut pathless = false;
    for key in ["unit", "hooks", "claude_hooks", "claude_skill", "skill"] {
        if state.get(key).is_none() {
            continue;
        }
        if key == "skill" && (state.get("codex_profiles").is_some() || state.get("mcp").is_some()) {
            notes.push("Kept the shared skill while a Codex registration is still recorded.");
            continue;
        }
        if key.starts_with("claude_") && state["claude_dir"] != json!(paths.claude) {
            preserved.push(key);
            continue;
        }
        if state["locations"].get(key).is_none() {
            pathless = true;
            preserved.push(key);
            continue;
        }
        if paths.target(key).is_none() || state["locations"][key] != paths.location(key)? {
            preserved.push(key);
            continue;
        }
        let changed = match key {
            #[cfg(target_os = "linux")]
            "unit" => systemd::remove(&paths, &state[key]).await?,
            #[cfg(not(target_os = "linux"))]
            "unit" => true,
            "claude_hooks" => claude::remove_hooks(&paths, &state[key])?,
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
                } else {
                    &paths.skill
                };
                match read(file)? {
                    None => false,
                    Some(text) if state[key] == text => {
                        fs::remove_file(file)?;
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
            state["locations"].as_object_mut().unwrap().remove(key);
            if state.get("claude_hooks").is_none() && state.get("claude_skill").is_none() {
                state.as_object_mut().unwrap().remove("claude_dir");
            }
            removed.push(key);
            save(&manifest, &state)?;
        }
    }
    if pathless {
        notes.push("Kept entries without a recorded path. Repeat setup in their original home before removing them.");
    }
    Ok(
        json!({"unregistered":removed,"preserved_modified":preserved,"notes":notes,"data_preserved":true}),
    )
}

pub async fn doctor() -> Result<Value> {
    let p = Paths::get()?;
    let dir = state_path()?;
    let (worker, daemon_error) =
        match timeout(Duration::from_secs(2), crate::daemon::inspect(&dir)).await {
            Ok(Ok(Some(worker))) => (worker, None),
            Ok(Ok(None)) => (Default::default(), Some("daemon is not running".to_owned())),
            Ok(Err(e)) => (Default::default(), Some(e.to_string())),
            Err(e) => (Default::default(), Some(e.to_string())),
        };
    let socket_error = codex::probe().await.err().map(|e| e.to_string());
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
    #[cfg(target_os = "linux")]
    let service = systemd::status(&p, &dir, worker.pid);
    #[cfg(not(target_os = "linux"))]
    let service = json!({"active":null,"enabled":null});
    let mut claude = claude::inspect(&p);
    claude["version"] = json!(version("claude"));
    Ok(json!({
        "claude":claude,
        "version":env!("CARGO_PKG_VERSION"),"binary":p.exe,"state":dir,
        "database_readable":db,"state_private":platform::private(&dir).unwrap_or(false),
        "skill":read(&p.skill)?.as_deref()==Some(SKILL),
        "daemon_reachable":daemon_error.is_none(),"daemon_error":daemon_error,"systemd":service,
        "daemon_version":worker.version,"daemon_binary_matches":worker.binary_matches,"daemon_auto_update":worker.auto_update,
        "daemon_auto_update_error":worker.auto_update_error,
        "codex":{"version":version("codex"),"mcp":mcp(&codex::profile()?).ok().flatten().is_some_and(|v|matches_mcp(&v,&p.exe)),"socket_reachable":socket_error.is_none(),"socket_error":socket_error,"worker_matches":worker.target_matches},
        "agy":{"version":version("agy"),"hooks":hooks}
    }))
}
