mod adapter;
mod agy;
mod claude;
mod codex;
mod mcp;
mod output;
mod setup;
mod store;

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand, ValueEnum};
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::PathBuf,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    time::sleep,
};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// codex:THREAD_ID, agy:SESSION_ID or claude:SESSION_ID (auto-detected in Codex and Claude Code)
    #[arg(long, global = true)]
    session: Option<String>,
    /// Print machine-readable JSON instead of the terminal view
    #[arg(long, global = true)]
    json_output: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Subcommand)]
enum Command {
    /// Create a named consortium
    Create { name: String },
    /// List local consortia and participant counts
    List,
    /// Delete a consortium and its stored messages
    Delete {
        name: String,
        #[arg(long, required = true)]
        confirm: bool,
    },
    /// Join as a unique alias, retaining membership across restarts
    Join {
        name: String,
        #[arg(long = "as")]
        alias: String,
    },
    /// Leave and release your alias
    Leave,
    /// Remove a participant as the local operator
    Remove { name: String, alias: String },
    /// Change your alias
    Rename { alias: String },
    /// List participating sessions by alias and harness
    Members,
    /// Show current session and membership
    Whoami,
    /// Queue a direct message to an alias
    Send { alias: String, body: String },
    /// Reply to a received DM by message ID
    Reply { id: i64, body: String },
    /// Show received DMs and membership events
    Inbox {
        /// Only show this message from your own inbox
        #[arg(long)]
        id: Option<i64>,
    },
    /// Run inside an Antigravity background task for live notifications
    Listen {
        /// Check whether this membership already has a listener
        #[arg(long)]
        status: bool,
        /// Stop live notifications and suppress automatic recovery until started manually
        #[arg(long, conflicts_with = "status")]
        stop: bool,
    },
    /// Show messages exchanged with a participant
    History { alias: String },
    /// Configure which future membership events wake this session
    Events {
        #[command(subcommand)]
        action: Preference,
    },
    /// Manage the Codex delivery worker
    Daemon { action: Service },
    /// Run a delivery worker for a custom harness using a JSON-RPC executable
    Adapter {
        harness: String,
        executable: PathBuf,
    },
    /// Run an ACP stdio bridge in front of agy acp
    Acp,
    /// Print workspace hooks.json, or handle a hook from stdin
    Hook { action: Hook },
    /// Serve session-bound Codex MCP tools over stdio
    Mcp,
    /// Install skill and integrations for the specified harness or all
    Setup {
        harness: Option<Harness>,
        /// Enable and start the user systemd service
        #[arg(long)]
        service: bool,
    },
    /// Inspect local integration health without changing the installation
    Doctor,
    /// Remove managed integrations, keeping binary and data
    Uninstall,
    /// Install the shared skill for this user
    Install,
}
#[derive(Clone, Subcommand)]
enum Preference {
    Status,
    Enable { event: Event },
    Disable { event: Event },
}
#[derive(Clone, Copy, ValueEnum)]
enum Event {
    #[value(name = "member.joined")]
    Joined,
    #[value(name = "member.left")]
    Left,
    #[value(name = "member.renamed")]
    Renamed,
}
impl Event {
    fn name(self) -> &'static str {
        match self {
            Self::Joined => "member.joined",
            Self::Left => "member.left",
            Self::Renamed => "member.renamed",
        }
    }
}
#[derive(Clone, Copy, ValueEnum)]
enum Harness {
    Codex,
    Agy,
    Claude,
}
#[derive(Clone, Copy, ValueEnum)]
enum Service {
    Run,
    Start,
    Stop,
    Status,
}
#[derive(Clone, Copy, ValueEnum)]
enum Hook {
    Config,
    Start,
    PreInvocation,
    /// Claude Code asyncRewake and SessionEnd handler
    Claude,
    Stop,
}

fn state_path() -> Result<PathBuf> {
    let path = if let Some(dir) = env::var_os("CSTM_HOME") {
        PathBuf::from(dir)
    } else {
        let base = env::var_os("XDG_STATE_HOME").map(PathBuf::from).unwrap_or(
            PathBuf::from(env::var_os("HOME").context("missing HOME")?).join(".local/state"),
        );
        base.join("cstm")
    };
    ensure!(path.is_absolute(), "CSTM_HOME must be absolute");
    Ok(path)
}

fn home() -> Result<PathBuf> {
    let path = state_path()?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&path)?;
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_dir() && meta.permissions().mode() & 0o077 == 0,
        "Use a private directory (0700) for {}",
        path.display()
    );
    Ok(path)
}

fn install() -> Result<Value> {
    use std::io::Write;
    let dir = PathBuf::from(env::var_os("HOME").context("missing HOME")?)
        .join(".agents/skills/consortium");
    fs::create_dir_all(&dir)?;
    let path = dir.join("SKILL.md");
    let skill = include_str!("../skills/consortium/SKILL.md");
    if fs::read_to_string(&path).ok().as_deref() != Some(skill) {
        fs::File::create_new(&path)
            .context("cannot install skill without overwriting an existing file")?
            .write_all(skill.as_bytes())?;
    }
    Ok(json!({"skill":path}))
}

async fn daemon(action: Service) -> Result<Value> {
    let dir = home()?;
    let path = dir.join("control.sock");
    let running = match UnixStream::connect(&path).await {
        Ok(s) => Some(s),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            None
        }
        Err(e) => return Err(e).context("cannot inspect daemon from this environment"),
    };
    match action {
        Service::Status => Ok(json!({"running":running.is_some()})),
        Service::Stop => {
            let mut s = running.context("daemon is not running")?;
            s.write_all(b"q").await?;
            s.read_to_end(&mut vec![]).await?;
            Ok(json!({"running":false}))
        }
        Service::Start => {
            if running.is_none() {
                use std::os::unix::process::CommandExt;
                let mut child = std::process::Command::new(env::current_exe()?)
                    .args(["daemon", "run"])
                    .process_group(0)
                    .current_dir(&dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(
                        fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(dir.join("daemon.log"))?,
                    )
                    .spawn()?;
                for _ in 0..60 {
                    if UnixStream::connect(&path).await.is_ok() {
                        return Ok(json!({"running":true}));
                    }
                    ensure!(child.try_wait()?.is_none(), "daemon failed, see daemon.log");
                    sleep(Duration::from_millis(50)).await;
                }
                bail!("daemon startup timed out");
            }
            Ok(json!({"running":true}))
        }
        Service::Run => {
            let lock = fs::File::create(dir.join("daemon.lock"))?;
            lock.try_lock().context("daemon already running")?;
            if path.exists() {
                fs::remove_file(&path)?;
            }
            let mut db = store::open()?;
            let listener = UnixListener::bind(&path)?;
            let mut timer = tokio::time::interval(Duration::from_millis(500));
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
            let mut jobs = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    _=term.recv()=>break,
                    _=tokio::signal::ctrl_c()=>break,
                    conn=listener.accept()=>{
                        let(mut s,_)=conn?;
                        if matches!(tokio::time::timeout(Duration::from_secs(1),s.read_u8()).await,Ok(Ok(b'q'))){
                            drop(listener);fs::remove_file(&path)?;break;
                        }
                    }
                    _=timer.tick(), if jobs.len()<8=>{
                        if let Some(job)=store::claim(&mut db,"codex",None)?{
                            jobs.spawn(async move{
                                let status=codex::deliver(&job).await;
                                (job.id,status)
                            });
                        }
                    }
                    Some(done)=jobs.join_next()=>{
                        let (id,status)=done?;
                        store::finish(&db,id,status)?;
                    }
                }
            }
            if path.exists() {
                fs::remove_file(path)?;
            }
            Ok(json!({"running":false}))
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    use std::process::ExitCode;
    let cli = Cli::try_parse().unwrap_or_else(|e| {
        if e.use_stderr()
            && env::args_os()
                .skip(1)
                .take_while(|a| a != "--")
                .any(|a| a == "--json-output")
        {
            eprintln!("{}", json!({"error": e.render().to_string().trim_end()}));
            std::process::exit(e.exit_code());
        }
        e.exit()
    });
    if matches!(
        cli.command,
        Command::Hook {
            action: Hook::Claude
        }
    ) {
        return match claude::hook().await {
            Ok(Some(notice)) => {
                eprintln!("{notice}");
                ExitCode::from(2)
            }
            Ok(None) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("cstm hook: {error:#}");
                ExitCode::FAILURE
            }
        };
    }
    let json = cli.json_output;
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let message = format!("{e:#}");
            if json {
                eprintln!("{}", json!({"error":message}));
            } else {
                eprintln!("{}", output::error(&message));
            }
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<()> {
    use std::io::Write;
    let result = match cli.command.clone() {
        Command::Daemon { action } => daemon(action).await?,
        Command::Install => install()?,
        Command::Mcp => return mcp::serve(),
        Command::Setup { harness, service } => setup::apply(harness, service)?,
        Command::Doctor => setup::doctor().await?,
        Command::Uninstall => setup::uninstall()?,
        Command::Adapter {
            harness,
            executable,
        } => return adapter::run(&harness, &executable).await,
        Command::Hook { action } => agy::hook(action)?,
        Command::Acp => return agy::bridge().await,
        cmd => {
            let session = cli
                .session
                .or_else(|| env::var("CSTM_SESSION").ok())
                .or_else(|| {
                    env::var("CLAUDE_CODE_SESSION_ID")
                        .ok()
                        .map(|id| format!("claude:{id}"))
                })
                .or_else(|| {
                    env::var("CODEX_THREAD_ID")
                        .ok()
                        .map(|id| format!("codex:{id}"))
                });
            if let Command::Listen { status, stop } = cmd {
                agy::listen(session.as_deref(), status, stop).await?
            } else {
                store::execute(&mut store::open()?, session.as_deref(), cmd)?
            }
        }
    };
    let view = match (&cli.command, cli.json_output) {
        (
            Command::Hook {
                action: Hook::Config,
            },
            false,
        ) => serde_json::to_string_pretty(&result)?,
        (Command::Hook { .. }, _) | (_, true) => result.to_string(),
        (command, false) => output::render(command, &result),
    };
    match writeln!(std::io::stdout().lock(), "{view}") {
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        result => Ok(result?),
    }
}
