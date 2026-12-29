//! The participant vocabulary shared by local tools and remote transports.
//! Never deserialize arbitrary CLI arguments or a caller-supplied identity.
use crate::{Command, Event, Preference, message, remote, store};
use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use rusqlite::{Connection, TransactionBehavior};
use serde_json::{Value, json};

/// A transport selects the caller's capabilities before parsing the tool input.
/// Only the original Codex integration may also create local consortia.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Codex,
    Participant,
    Manual,
}

/// Clients that predate include_observers consume an array. Extract that
/// array only when they omitted the flag. MCP can still send the count in
/// a separate block. Explicit false requests one object without labels.
pub fn legacy_members(args: &Value, result: &mut Value) -> Option<Value> {
    if args["action"] == "members" && args.get("include_observers").is_none() {
        return result.as_object_mut()?.remove("members");
    }
    None
}

pub fn parse(a: &Value, access: Access) -> Result<Command> {
    let field = |key: &str| {
        a[key]
            .as_str()
            .map(str::to_owned)
            .with_context(|| format!("expected {key}"))
    };
    let cmd = match field("action")?.as_str() {
        "list" => Command::List,
        "create" if access == Access::Codex => Command::Create {
            name: field("name")?,
        },
        "join" => Command::Join {
            listen: false,
            name: field("name")?,
            alias: field("alias")?,
        },
        "whoami" => Command::Whoami,
        "members" => Command::Members {
            observers: match a.get("include_observers") {
                None => false,
                Some(v) => v.as_bool().context("expected include_observers boolean")?,
            },
        },
        "inbox" => Command::Inbox {
            id: message::optional(&a["id"])?,
            page: message::Page::parse(a)?,
        },
        "history" => Command::History {
            alias: field("alias")?,
            page: message::Page::parse(a)?,
        },
        "send" => Command::Send {
            alias: field("alias")?,
            body: field("body")?,
        },
        "reply" => Command::Reply {
            id: message::id(&a["id"])?,
            body: field("body")?,
        },
        "ack" => Command::Ack {
            id: message::id(&a["id"])?,
        },
        "receipt" => Command::Receipt {
            id: message::id(&a["id"])?,
        },
        "rename" => Command::Rename {
            alias: field("alias")?,
        },
        "leave" => Command::Leave,
        "events" if access != Access::Manual => {
            let action = if a["event"].is_null() && a["enabled"].is_null() {
                Preference::Status
            } else {
                let event = Event::from_str(&field("event")?, false).map_err(anyhow::Error::msg)?;
                if a["enabled"].as_bool().context("expected enabled")? {
                    Preference::Enable { event }
                } else {
                    Preference::Disable { event }
                }
            };
            Command::Events { action }
        }
        _ => bail!("unsupported action"),
    };
    Ok(cmd)
}

pub fn encode(cmd: &Command) -> Result<Value> {
    use Command::*;
    Ok(match cmd {
        Join { alias, .. } => json!({"action":"join","alias":alias}),
        Whoami => json!({"action":"whoami"}),
        Members { observers } => json!({"action":"members","include_observers":observers}),
        Inbox { id, page } => {
            json!({"action":"inbox","id":id,"limit":page.limit,"after":page.after,"through":page.through,"latest":page.latest})
        }
        History { alias, page } => {
            json!({"action":"history","alias":alias,"limit":page.limit,"after":page.after,"through":page.through,"latest":page.latest})
        }
        Send { alias, body } => json!({"action":"send","alias":alias,"body":body}),
        Reply { id, body } => json!({"action":"reply","id":id,"body":body}),
        Ack { id } => json!({"action":"ack","id":id}),
        Receipt { id } => json!({"action":"receipt","id":id}),
        Rename { alias } => json!({"action":"rename","alias":alias}),
        Leave => json!({"action":"leave"}),
        Events {
            action: Preference::Status,
        } => json!({"action":"events"}),
        Events {
            action: Preference::Enable { event },
        } => json!({"action":"events","event":event.name(),"enabled":true}),
        Events {
            action: Preference::Disable { event },
        } => json!({"action":"events","event":event.name(),"enabled":false}),
        _ => bail!("not a participant action"),
    })
}

// Choose a destination under the same lock that enforces single membership.
// Never hold the database lock while contacting another machine.
pub fn execute(db: &mut Connection, sid: Option<&str>, cmd: Command) -> Result<Value> {
    if let Command::Join { name, alias, .. } = cmd {
        let sid = sid.context("no session; supply --session HARNESS:ID")?;
        join(db, sid, &name, &alias)?;
        return Ok(json!({"joined":name,"alias":alias}));
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let actor = match cmd {
        Command::Create { .. }
        | Command::List
        | Command::Remove { .. }
        | Command::Delete { .. } => None,
        _ => sid
            .map(|s| store::local_id(s).map(|(h, _)| (s, h)))
            .transpose()?,
    };
    if let Some(route) = remote::route(&tx, actor, &cmd)? {
        tx.commit()?;
        return route.execute(db, cmd);
    }
    let result = store::execute_in(&tx, actor, cmd)?;
    tx.commit()?;
    Ok(result)
}

// Return the exact membership created or reserved here. Never look it up
// after commit: a concurrent leave/rejoin would select another listener.
pub fn join(db: &mut Connection, sid: &str, name: &str, alias: &str) -> Result<i64> {
    let (h, _) = store::local_id(sid)?;
    let cmd = Command::Join {
        name: name.into(),
        alias: alias.into(),
        listen: false,
    };
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(route) = remote::route(&tx, Some((sid, h)), &cmd)? {
        let member = route.member();
        tx.commit()?;
        route.execute(db, cmd)?;
        return Ok(member);
    }
    let member = store::insert_member(&tx, sid, h, name, alias)?;
    tx.commit()?;
    Ok(member)
}
