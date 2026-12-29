mod actions;
mod adapter;
mod agy;
mod claude;
mod codex;
mod daemon;
mod delivery;
mod mcp;
mod message;
mod output;
mod platform;
mod remote;
mod setup;
mod store;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use platform::{home, state_path};
use serde_json::{Value, json};
use std::{env, fs, path::PathBuf};
use uuid::Uuid;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// HARNESS:ID such as manual:desk (auto-detected for Codex, Antigravity and Claude Code)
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
    /// List local consortia and registered remote connections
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
        /// Start live delivery in the same Antigravity background task
        #[arg(long)]
        listen: bool,
    },
    /// Leave and release your alias
    Leave,
    /// Remove a participant as the local operator
    Remove { name: String, alias: String },
    /// Change your alias
    Rename { alias: String },
    /// List participants and count live observers
    Members {
        /// Include observer labels and connection times in a separate list
        #[arg(long)]
        observers: bool,
    },
    /// Show current session and membership
    Whoami,
    /// Queue a direct message to an alias
    Send { alias: String, body: String },
    /// Send a reply and acknowledge the original DM on success
    Reply {
        #[arg(value_parser = message::parse, value_name = "UUID")]
        id: Uuid,
        body: String,
    },
    /// Acknowledge a received DM without replying and skip any unsent notification.
    ///
    /// Use after a preview or history lookup to signal receipt without opening
    /// the DM. Only the original recipient can do this. The first time and any
    /// started delivery are preserved. ACK does not wake the sender or accept
    /// work. Use reply if the sender needs a direct response.
    Ack {
        /// Full UUIDv4 from the current inbox
        #[arg(value_parser = message::parse, value_name = "UUID")]
        id: Uuid,
    },
    /// Check the delivery state and first ACK time for a DM you sent
    ///
    /// Use the UUID returned by send or reply. Only the original sending
    /// membership can check it, even after the recipient leaves. This lookup
    /// returns no message body and never acknowledges or wakes anyone.
    Receipt {
        #[arg(value_parser = message::parse, value_name = "UUID")]
        id: Uuid,
    },
    /// List DM previews and events, or open and acknowledge a DM with --id
    ///
    /// Listing never acknowledges a DM, even if its preview fits in full.
    /// Opening a DM, replying successfully or using ack records the first
    /// receipt and skips any unsent notification. Events have no ACK.
    Inbox {
        /// Open this item in full and automatically acknowledge it if it is a DM
        #[arg(long, value_parser = message::parse, value_name = "UUID",conflicts_with_all=["limit","after","through","latest"])]
        id: Option<Uuid>,
        #[command(flatten)]
        page: message::Page,
    },
    /// Run inside an Antigravity background task for live notifications
    Listen {
        /// Check whether this membership already has a listener
        #[arg(long)]
        status: bool,
        /// Stop live notifications and suppress automatic recovery until started manually
        #[arg(long, conflicts_with = "status")]
        stop: bool,
        /// Use the current Antigravity hook's one-time recovery request
        #[arg(long, value_name = "TOKEN", conflicts_with_all = ["status", "stop"])]
        recover: Option<String>,
    },
    /// Show full DMs and receipt times without acknowledging them
    ///
    /// A missing ACK does not prove a message is unread. ACK records receipt
    /// only. Request a reply if you need a decision or a completion report.
    History {
        alias: String,
        #[command(flatten)]
        page: message::Page,
    },
    /// Configure which future membership events wake this session
    Events {
        #[command(subcommand)]
        action: Preference,
    },
    /// Manage the Codex delivery and remote synchronization worker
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
    /// Serve MCP over stdio (defaults to Codex thread identity)
    Mcp {
        /// Bind a trusted launcher to one custom session, e.g. manual:desk
        #[arg(long, conflicts_with = "credential")]
        bind: Option<String>,
        /// Host-side file for a single manual participant in a shared room
        #[arg(long)]
        credential: Option<PathBuf>,
    },
    /// Inspect or change the host default or one local consortium's sharing settings
    Settings {
        /// Omit to manage the host default
        name: Option<String>,
        /// Show the running server version to authorized viewers (default off).
        /// Use inherit on a consortium to remove its override.
        #[arg(long, value_enum)]
        share_version: Option<VersionSetting>,
    },
    /// Issue a machine invitation, manual inbox key or viewer key
    Share {
        name: String,
        /// Write the secret to a new private file
        #[arg(long)]
        out: PathBuf,
        /// Issue a reusable credential for one shared manual inbox
        #[arg(long, conflicts_with_all = ["observer", "participate"])]
        manual: bool,
        /// Allow live observation and full history, including past DMs
        #[arg(long)]
        observer: bool,
        /// Allow one human participant with a manual inbox
        #[arg(long)]
        participate: bool,
        /// Public name for this observer in members --observers
        #[arg(long, requires = "observer")]
        label: Option<String>,
    },
    /// List grants without revealing credentials
    Shares,
    /// Revoke one grant and retire its remote participants
    Revoke { name: String, id: i64 },
    /// Revoke all grants and remote participants in one consortium
    Unshare { name: String },
    /// Run the sharing server in the foreground on a loopback address
    Serve {
        #[arg(long, default_value = "127.0.0.1:7477")]
        listen: std::net::SocketAddr,
    },
    /// Register a remote consortium under a local name (does not join)
    Connect {
        name: String,
        #[arg(long)]
        server: String,
        #[arg(long)]
        invite: PathBuf,
    },
    /// Retire this connection and its memberships
    Disconnect {
        name: String,
        /// Remove only the local registration when the host is unavailable
        #[arg(long)]
        forget: bool,
    },
    /// Exchange pending notifications and receipts once (also done by the daemon)
    Sync { name: String },
    /// Install skill and integrations for the specified harness or all
    Setup {
        harness: Option<Harness>,
        /// Enable and start the Linux systemd user service with automatic worker updates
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
#[derive(Clone, Copy, ValueEnum)]
enum VersionSetting {
    On,
    Off,
    Inherit,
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

fn install() -> Result<Value> {
    use std::io::Write;
    let dir = platform::user_home()?.join(".agents/skills/consortium");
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
    let result = match cli.command {
        Command::Daemon { action } => daemon::manage(action).await.and_then(|(running, exit)| {
            print_result(&cli.command, json, json!({"running": running}))?;
            Ok(exit)
        }),
        _ => run(cli).await.map(|()| ExitCode::SUCCESS),
    };
    match result {
        Ok(exit) => exit,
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
    let result = match cli.command.clone() {
        Command::Install => install()?,
        Command::Mcp { bind, credential } => return mcp::serve(bind, credential),
        Command::Serve { listen } => return remote::serve(listen, cli.json_output).await,
        Command::Settings {
            name,
            share_version,
        } => remote::settings(name.as_deref(), share_version)?,
        Command::Share {
            name,
            out,
            manual,
            observer,
            participate,
            label,
        } => {
            let kind = match (observer, participate) {
                (true, true) => "observer+human",
                (true, false) => "observer",
                (false, true) => "human",
                (false, false) if manual => "manual",
                _ => "invite",
            };
            remote::share(&name, &out, kind, label.as_deref())?
        }
        Command::Shares => remote::shares()?,
        Command::Revoke { name, id } => remote::revoke(&name, Some(id))?,
        Command::Unshare { name } => remote::revoke(&name, None)?,
        Command::Connect {
            name,
            server,
            invite,
        } => remote::connect(&name, &server, &invite)?,
        Command::Disconnect { name, forget } => remote::disconnect(&name, forget)?,
        Command::Sync { name } => remote::sync(&name)?,
        Command::Setup { harness, service } => setup::apply(harness, service).await?,
        Command::Doctor => setup::doctor().await?,
        Command::Uninstall => setup::uninstall().await?,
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
                    env::var("ANTIGRAVITY_CONVERSATION_ID")
                        .ok()
                        .map(|id| format!("agy:{id}"))
                })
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
            if let Command::Join {
                name,
                alias,
                listen: true,
            } = cmd
            {
                return agy::join_and_listen(session.as_deref(), &name, &alias, |result| {
                    print_result(&cli.command, cli.json_output, result)
                })
                .await;
            }
            if let Command::Listen {
                status,
                stop,
                recover,
            } = cmd
            {
                agy::listen(session.as_deref(), status, stop, recover.as_deref()).await?
            } else {
                actions::execute(&mut store::open()?, session.as_deref(), cmd)?
            }
        }
    };
    print_result(&cli.command, cli.json_output, result)
}

fn print_result(command: &Command, json_output: bool, result: Value) -> Result<()> {
    use std::io::Write;
    let view = match (command, json_output) {
        (
            Command::Hook {
                action: Hook::Config,
            },
            false,
        ) => serde_json::to_string_pretty(&result)?,
        // Preserve the original array for scripts. With --observers, both
        // lists are named so an observer can never become a DM target.
        (Command::Members { observers: false }, true) if result["members"].is_array() => {
            result["members"].to_string()
        }
        (Command::Hook { .. }, _) | (_, true) => result.to_string(),
        (command, false) => output::render(command, &result),
    };
    match writeln!(std::io::stdout().lock(), "{view}") {
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        result => Ok(result?),
    }
}
