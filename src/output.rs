//! Human CLI views. Keep transport payloads and JSON output separate.
use crate::{Command, Event};
use serde_json::Value;
use std::{
    env,
    io::{self, IsTerminal},
};
use time::{OffsetDateTime, UtcOffset};
use unicode_width::UnicodeWidthStr;

struct Style(bool);

impl Style {
    fn for_stream(stream: impl IsTerminal) -> Self {
        Self(
            stream.is_terminal()
                && env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
                && env::var("TERM").as_deref() != Ok("dumb"),
        )
    }
    fn paint(&self, code: &str, s: &str) -> String {
        if self.0 {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_owned()
        }
    }
    fn title(&self, s: &str) -> String {
        self.paint("1", s)
    }
    fn muted(&self, s: &str) -> String {
        self.paint("2", s)
    }
    fn accent(&self, s: &str) -> String {
        self.paint("1;36", s)
    }
    fn ok(&self, s: &str) -> String {
        self.paint("1;32", s)
    }
    fn warn(&self, s: &str) -> String {
        self.paint("1;33", s)
    }
}

// Neutralize terminal controls in message bodies, paths and external diagnostics.
fn clean(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_control() || matches!(c,'\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                '�'
            } else {
                c
            }
        })
        .collect()
}
fn text(v: &Value) -> String {
    clean(v.as_str().unwrap_or("—"))
}
fn items(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
pub fn error(message: &str) -> String {
    let style = Style::for_stream(io::stderr());
    format!("{} {}", style.paint("1;31", "✗"), clean(message))
}

struct Report<'a> {
    style: &'a Style,
    lines: Vec<String>,
    warnings: usize,
}
impl Report<'_> {
    fn section(&mut self, name: &str, version: &Value) {
        let suffix = version
            .as_str()
            .map(|v| v.strip_prefix("codex-cli ").unwrap_or(v))
            .map(|v| format!("  {}", self.style.muted(&clean(v))))
            .unwrap_or_default();
        self.lines
            .push(format!("\n  {}{suffix}", self.style.title(name)));
    }
    fn check(&mut self, label: &str, pass: bool, details: &str) {
        let icon = if pass {
            self.style.ok("✓")
        } else {
            self.warnings += 1;
            self.style.warn("!")
        };
        let value = if pass {
            details.to_string()
        } else {
            self.style.warn(details)
        };
        self.lines.push(format!("    {icon}  {label:<15} {value}"));
    }
    fn connection(&mut self, label: &str, connected: &Value, error: &Value) {
        let pass = connected == true;
        self.check(label, pass, if pass { "Connected" } else { "Unreachable" });
        if let Some(err) = error.as_str().filter(|_| !pass) {
            self.lines
                .push(format!("       ↳ {}", self.style.muted(&clean(err))));
        }
    }
    fn installed(&mut self, label: &str, pass: &Value) {
        self.check(
            label,
            pass == true,
            if pass == true {
                "Configured"
            } else {
                "Missing or changed"
            },
        );
    }
}

fn doctor(v: &Value, s: &Style) -> String {
    let mut r = Report {
        style: s,
        lines: vec![],
        warnings: 0,
    };
    r.section("Local", &Value::Null);
    r.connection("Daemon", &v["daemon_reachable"], &v["daemon_error"]);
    let unit = &v["systemd"];
    let current = v["daemon_binary_matches"] == true && v["daemon_version"] == v["version"];
    let update_error = v["daemon_auto_update_error"].as_str();
    let needs_setup =
        unit["managed_worker"] == true && v["daemon_auto_update"] != true && update_error.is_none();
    if v["daemon_reachable"] == true {
        let version = v["daemon_version"]
            .as_str()
            .map(|version| format!("v{}", clean(version)))
            .unwrap_or_else(|| "Version unavailable".into());
        let details = if current && needs_setup {
            "service needs setup for automatic updates"
        } else if current && v["daemon_auto_update"] == true {
            "automatic updates enabled"
        } else if current {
            "matches CLI"
        } else if v["daemon_binary_matches"] == false {
            "different executable from CLI"
        } else if v["daemon_version"].is_string() && v["daemon_version"] != v["version"] {
            "different version from CLI"
        } else {
            "could not verify executable"
        };
        r.check(
            "Daemon binary",
            current && !needs_setup,
            &format!("{version} · {details}"),
        );
        if let Some(reason) = update_error {
            r.check("Auto update", false, &clean(reason));
        }
    }
    #[cfg(target_os = "linux")]
    if unit["active"].is_null() && unit["enabled"].is_null() {
        r.lines.push(format!(
            "    {}  {:<15} {}",
            s.muted("·"),
            "systemd",
            "Unavailable here"
        ));
    } else {
        let running = unit["active"] == "active";
        let enabled = unit["enabled"] == "enabled";
        let status = format!("{}  ·  {}", text(&unit["active"]), text(&unit["enabled"]));
        if unit["active"] == "inactive" && !enabled && v["daemon_reachable"] == true {
            r.lines
                .push(format!("    {}  {:<15} {status}", s.muted("·"), "systemd"));
        } else {
            r.check("systemd", running && enabled, &status);
        }
    }
    let readable = v["database_readable"] == true;
    r.check(
        "Database",
        readable,
        if readable {
            "Readable"
        } else {
            "Cannot read database"
        },
    );
    let private = v["state_private"] == true;
    r.check(
        "State folder",
        private,
        if private {
            "Private"
        } else {
            "Check directory and permissions"
        },
    );
    r.installed("Shared skill", &v["skill"]);
    let codex = &v["codex"];
    r.section("Codex", &codex["version"]);
    if codex["version"].is_null() {
        r.check("CLI", false, "Unavailable");
    }
    r.installed("MCP", &codex["mcp"]);
    if v["daemon_reachable"] == true {
        r.check(
            "Daemon target",
            codex["worker_matches"] == true,
            match codex["worker_matches"].as_bool() {
                Some(true) => "Matches this shell",
                Some(false) => {
                    "Different Codex connection. Check the daemon environment and restart it."
                }
                None => "Could not verify the daemon's Codex connection settings",
            },
        );
    }
    r.connection(
        "App Server",
        &codex["socket_reachable"],
        &codex["socket_error"],
    );
    let agy = &v["agy"];
    r.section("Antigravity", &agy["version"]);
    if agy["version"].is_null() {
        r.check("CLI", false, "Unavailable");
    }
    r.installed("Hooks", &agy["hooks"]);
    if agy["version"].is_string() {
        r.lines.push(format!(
            "    {}  {:<15} {}",
            s.muted("·"),
            "Live delivery",
            "cstm --session agy:ID listen --status"
        ));
    }
    let claude = &v["claude"];
    r.section("Claude Code", &claude["version"]);
    if claude["version"].is_null() {
        r.check("CLI", false, "Unavailable");
    }
    r.installed("Skill", &claude["skill"]);
    r.installed("Hooks", &claude["hooks"]);
    let summary = match r.warnings {
        0 => s.ok("✓ All checks passed"),
        1 => s.warn("! 1 issue"),
        n => s.warn(&format!("! {n} issues")),
    };
    let mut lines = vec![format!(
        "  {}  {}    {summary}",
        s.accent("Consortium"),
        s.muted(&format!("v{}", text(&v["version"])))
    )];
    lines.extend(r.lines);
    if r.warnings > 0 {
        let before = lines.len();
        if v["daemon_reachable"] != true {
            let hint = if unit["active"] == "active" {
                "Check socket access in a regular terminal."
            } else if unit["enabled"] == "enabled" {
                "Inspect the service with systemctl --user status cstm.service."
            } else {
                "Start the local worker with cstm daemon start."
            };
            lines.push(format!("  {hint}"));
        } else if update_error.is_some() {
            lines.push(
                "  Inspect the service launch path with systemctl --user cat cstm.service.".into(),
            );
        } else if !current || needs_setup {
            let hint = if v["daemon_auto_update"] == true && unit["managed_worker"] == true {
                "Allow the service to finish active deliveries and restart, then run cstm doctor again."
            } else if needs_setup {
                "Run your original cstm setup command with --service once to enable automatic updates."
            } else if unit["active"] == "active" || v["daemon_auto_update"] == true {
                "Inspect the running service with systemctl --user status cstm.service."
            } else {
                "For a manual worker, run cstm daemon stop followed by cstm daemon start."
            };
            lines.push(format!("  {hint}"));
        }
        if codex["socket_reachable"] != true {
            let tip = if cfg!(windows) || env::var_os("CSTM_CODEX_WS").is_some() {
                "  Check the App Server, CSTM_CODEX_WS and CSTM_CODEX_TOKEN_FILE."
            } else {
                "  Check the Codex App Server and CSTM_CODEX_SOCKET."
            };
            lines.push(tip.into());
        }
        if v["skill"] != true
            || codex["mcp"] != true
            || agy["hooks"] != true
            || claude["hooks"] != true
            || claude["skill"] != true
        {
            lines.push(format!(
                "  Review integration options with {}.",
                s.accent("cstm setup --help")
            ));
        }
        if lines.len() > before {
            lines.insert(before, String::new());
        }
    }
    lines.push(format!("\n  {}  {}", s.muted("Binary"), text(&v["binary"])));
    lines.push(format!("  {}   {}", s.muted("State"), text(&v["state"])));
    lines.join("\n")
}

fn roster(v: &Value, members: bool, s: &Style) -> String {
    let rows = items(v.get("members").unwrap_or(v));
    let (heading, key, prefix) = if members {
        ("Members", "alias", "@")
    } else {
        ("Consortia", "name", "")
    };
    if rows.is_empty() {
        return if members {
            "No participants yet.".into()
        } else {
            "No consortia yet. Create one with cstm create NAME.".into()
        };
    }
    let width = rows
        .iter()
        .map(|r| text(&r[key]).width())
        .max()
        .unwrap_or_default()
        .min(32);
    let mut lines = vec![format!(
        "  {}  {}",
        s.title(heading),
        s.muted(&rows.len().to_string())
    )];
    if members && let Some(count) = v["observer_count"].as_u64() {
        lines[0].push_str(&format!(
            "    {}  {}",
            s.title("Observers"),
            s.muted(&count.to_string())
        ));
    }
    for row in rows {
        let name = text(&row[key]);
        let pad = " ".repeat(width.saturating_sub(name.width()));
        let detail = if members {
            text(&row["harness"])
        } else {
            let n = &row["members"];
            let count = format!("{n} {}", if n == 1 { "member" } else { "members" });
            match row["location"].as_str() {
                Some("remote") => "Remote".into(),
                Some("shared") => format!("{count} · Shared"),
                _ => count,
            }
        };
        lines.push(format!(
            "    {}{pad}   {detail}",
            s.accent(&format!("{prefix}{name}"))
        ));
    }
    if let Some(observers) = v["observers"].as_array() {
        for observer in observers {
            lines.push(format!(
                "    {}   {} · connected {}",
                s.muted("Observer"),
                text(&observer["label"]),
                timestamp(&observer["connected_at"])
            ));
        }
    }
    lines.join("\n")
}

fn timestamp(v: &Value) -> String {
    let Some(utc) = v
        .as_i64()
        .and_then(|t| OffsetDateTime::from_unix_timestamp(t).ok())
    else {
        return "—".into();
    };
    let local = UtcOffset::local_offset_at(utc).ok();
    let t = utc.to_offset(local.unwrap_or(UtcOffset::UTC));
    format!(
        "{} {:02}:{:02}{}",
        t.date(),
        t.hour(),
        t.minute(),
        if local.is_some() { "" } else { " UTC" }
    )
}

fn delivery_state(value: &Value, s: &Style) -> String {
    match value.as_str() {
        Some("submitted") => s.ok("✓ Submitted"),
        Some("pending") => s.warn("○ Pending"),
        Some("sending") => s.accent("↗ Sending"),
        Some("unknown") => s.warn("? Delivery unknown"),
        Some("skipped") => s.muted("Notification skipped"),
        Some("rejected") => s.warn("Notification not accepted"),
        Some("manual") => s.muted("Manual inbox"),
        Some("quiet") => s.muted("Inbox only"),
        Some("cancelled") => s.muted("× Cancelled"),
        _ => s.muted(&text(value)),
    }
}

fn messages(v: &Value, s: &Style, heading: &str) -> String {
    let rows = items(v.get("items").unwrap_or(v));
    if rows.is_empty() {
        return format!("  {heading}  ·  No messages yet.");
    }
    let mut lines = vec![format!(
        "  {}  {}",
        s.title(heading),
        s.muted(&rows.len().to_string())
    )];
    for row in rows {
        let source = text(&row["from"]);
        let route = match row["kind"].as_str() {
            Some("member.joined") => format!("+ @{source} joined"),
            Some("member.left") => format!("− @{source} left"),
            Some("member.renamed") => format!("@{source} renamed to @{}", text(&row["body"])),
            _ => format!("@{source} → @{}", text(&row["to"])),
        };
        let state = delivery_state(&row["state"], s);
        let reply = row["reply_to"]
            .as_str()
            .map(|id| format!("  ↳ #{}", clean(id)))
            .unwrap_or_default();
        let ack = if row["acknowledged_at"].is_i64() {
            format!(
                "  ·  {}",
                s.ok(&format!("ACK {}", timestamp(&row["acknowledged_at"])))
            )
        } else if row["ack_pending"] == true {
            format!(
                "  ·  {}",
                s.warn("ACK unconfirmed · retry inbox --id or ack")
            )
        } else {
            String::new()
        };
        lines.push(format!(
            "\n  {}  {}{reply}  ·  {}  ·  {state}{ack}",
            s.accent(&format!("#{}", text(&row["id"]))),
            s.title(&route),
            s.muted(&timestamp(&row["created"]))
        ));
        if let Some(preview) = row["preview"].as_str() {
            let suffix = if row["truncated"] == true { "…" } else { "" };
            lines.push(format!(
                "    {} {}{suffix}",
                s.muted("│"),
                clean(&preview.replace(['\n', '\r', '\t', '\u{2028}', '\u{2029}'], " "))
            ));
        } else if row["kind"] == "dm" {
            for line in row["body"].as_str().unwrap_or_default().lines() {
                lines.push(format!("    {} {}", s.muted("│"), clean(line)));
            }
        }
    }
    if rows.iter().any(|row| row.get("preview").is_some()) {
        lines.push(s.muted(
            "\n  Previews only. Use cstm inbox --id UUID to open and acknowledge a DM.\n  cstm ack UUID marks receipt silently. Use cstm reply UUID TEXT for direct confirmation.",
        ));
    }
    if let Some(next) = v["next"].as_str() {
        lines.push(format!(
            "  Next page  --after {} --through {}",
            clean(next),
            text(&v["through"])
        ));
    }
    lines.join("\n")
}

pub fn render(command: &Command, v: &Value) -> String {
    use Command::*;
    let s = Style::for_stream(io::stdout());
    let ok = s.ok("✓");
    let mut result = match command {
        Doctor => doctor(v, &s),
        List => roster(v, false, &s),
        Members { .. } => roster(v, true, &s),
        Inbox { .. } => messages(v, &s, "Inbox"),
        Listen { .. } => {
            if v["paused"] == true {
                if v["listening"] == true {
                    "○ Antigravity listener stopping · recovery paused".into()
                } else {
                    "○ Antigravity listener stopped · recovery paused".into()
                }
            } else if v["listening"] == true {
                s.ok("● Antigravity listener running")
            } else {
                "○ Antigravity listener stopped".into()
            }
        }
        History { alias, .. } => messages(v, &s, &format!("History with @{}", clean(alias))),
        Create { .. } => format!("{ok} Created {}", s.accent(&text(&v["created"]))),
        Settings { name, .. } => {
            let scope = name
                .as_deref()
                .map(clean)
                .unwrap_or_else(|| "Host default".into());
            let source = match (name, v["source"].as_str()) {
                (None, _) => "",
                (_, Some("consortium")) => " (consortium override)",
                _ => " (inherited from host)",
            };
            let value = if v["share_version"] == true {
                "on"
            } else {
                "off"
            };
            format!("{} · share-version {value}{source}", s.accent(&scope))
        }
        Delete { .. } => format!("{ok} Deleted {}", text(&v["deleted"])),
        Join { .. } => format!(
            "{ok} Joined {} as @{}{}",
            s.accent(&text(&v["joined"])),
            text(&v["alias"]),
            if v["listening"] == true {
                " · Antigravity listener running"
            } else {
                ""
            }
        ),
        Leave => format!("{ok} Left as @{}", text(&v["left"])),
        Ack { .. } => format!(
            "{ok} Acknowledged #{} · {}",
            text(&v["id"]),
            timestamp(&v["acknowledged_at"])
        ),
        Receipt { .. } => {
            let ack = if v["acknowledged_at"].is_i64() {
                s.ok(&format!("ACK {}", timestamp(&v["acknowledged_at"])))
            } else {
                s.muted("No ACK recorded")
            };
            format!(
                "  {}  ·  {}  ·  {ack}",
                s.accent(&format!("#{}", text(&v["id"]))),
                delivery_state(&v["state"], &s)
            )
        }
        Remove { name, .. } => format!("{ok} Removed @{} from {}", text(&v["left"]), clean(name)),
        Rename { .. } => format!("{ok} Renamed to @{}", text(&v["alias"])),
        Whoami => format!(
            "  {}  ·  {}\n  {}",
            s.accent(&format!("@{}", text(&v["alias"]))),
            s.title(&text(&v["consortium"])),
            s.muted(&text(&v["session"]))
        ),
        Send { .. } | Reply { .. } => format!(
            "{} {} #{} for @{}",
            s.accent("↗"),
            if v["state"] == "manual" {
                "Saved to manual inbox"
            } else {
                "Queued"
            },
            text(&v["id"]),
            text(&v["to"])
        ),
        Events { .. } => {
            let mut lines = vec![s.title("  Wake on membership events")];
            for event in [Event::Joined, Event::Left, Event::Renamed] {
                let name = event.name();
                let status = if items(&v["wake_on"]).iter().any(|e| e == name) {
                    s.ok("✓ Wake")
                } else {
                    s.muted("· Inbox only")
                };
                lines.push(format!("    {name:<18} {status}"));
            }
            lines.join("\n")
        }
        Daemon { .. } => {
            if v["running"] == true {
                s.ok("● Daemon running")
            } else {
                "○ Daemon stopped".into()
            }
        }
        Install | Setup { .. } => {
            let mut lines = vec![format!("{ok} Shared skill  {}", text(&v["skill"]))];
            for (key, label) in [
                ("codex_mcp", "Codex MCP configured"),
                ("agy_hooks", "Antigravity hooks configured"),
                ("claude_hooks", "Claude Code skill and hooks configured"),
                (
                    "service_requested",
                    "User service running with automatic updates",
                ),
            ] {
                if v[key] == true {
                    lines.push(format!("{ok} {label}"));
                }
            }
            lines.join("\n")
        }
        Uninstall => {
            let names = |key: &str| {
                items(&v[key])
                    .iter()
                    .map(text)
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let mut lines = vec![];
            if !items(&v["unregistered"]).is_empty() {
                lines.push(format!("{ok} Unregistered {}", names("unregistered")));
            }
            if !items(&v["preserved_modified"]).is_empty() {
                lines.push(format!(
                    "{} Kept entries with changes or unverified locations: {}",
                    s.warn("!"),
                    names("preserved_modified")
                ));
            }
            for note in items(&v["notes"]) {
                lines.push(format!("  {}", text(note)));
            }
            lines.push("  Binary and local data preserved.".into());
            lines.join("\n")
        }
        Share { .. } => format!(
            "{ok} Shared {} · {} #{} · saved to {}",
            text(&v["shared"]),
            text(&v["kind"]),
            v["id"],
            text(&v["file"])
        ),
        Shares => {
            if items(v).is_empty() {
                "No active grants.".into()
            } else {
                items(v)
                    .iter()
                    .map(|row| {
                        format!(
                            "  #{}   {}   {}   {}{}",
                            row["id"],
                            text(&row["name"]),
                            text(&row["kind"]),
                            timestamp(&row["created"]),
                            row.get("label")
                                .map_or_else(String::new, |v| format!("   {}", text(v)))
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        }
        Unshare { .. } | Revoke { .. } => format!(
            "{ok} Revoked {} grant(s) for {}",
            v["revoked"],
            text(&v["name"])
        ),
        Connect { .. } => format!(
            "{ok} Connected {} as {}",
            text(&v["host_name"]),
            text(&v["connected"])
        ),
        Disconnect { .. } => format!(
            "{ok} Disconnected {}{}",
            text(&v["disconnected"]),
            if v["local_only"] == true {
                " locally · revoke the grant on the host"
            } else {
                ""
            }
        ),
        Sync { .. } => format!(
            "{ok} Synced {} · {} new item(s)",
            text(&v["synced"]),
            v["imported"]
        ),
        Mcp { .. } | Serve { .. } | Acp | Adapter { .. } | Hook { .. } => {
            unreachable!("protocol output is handled directly")
        }
    };
    if let Some(warning) = v
        .get("warning")
        .or_else(|| v.get(0)?.get("warning"))
        .and_then(Value::as_str)
    {
        result.push_str(&format!("\n  {}", s.warn(&clean(warning))));
    }
    result
}
