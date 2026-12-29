//! All authorization and the corresponding state change share one SQLite
//! transaction, including for long-lived stdio connections.
use super::{ack, random_key, sync, valid_key};
use crate::{Command, VersionSetting, actions, mcp, store};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs::OpenOptions, io::Write, path::Path};

fn require_hosted(db: &Connection, name: &str) -> Result<()> {
    let local: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM rooms WHERE name=?1
         AND NOT EXISTS(SELECT 1 FROM links WHERE room=?1))",
        [name],
        |r| r.get(0),
    )?;
    ensure!(local, "expected a local consortium");
    Ok(())
}

// Resolve on the host, in the transaction that authorizes the viewer.
// A room's explicit off must win even if the host default is on.
#[derive(Default)]
struct SharingSettings {
    share_version: bool,
    overridden: bool,
}

fn sharing_settings(db: &Connection, room: Option<&str>) -> Result<SharingSettings> {
    let mut query = db.prepare_cached(
        "SELECT share_version,room IS NOT NULL FROM sharing_settings
         WHERE room IS NULL OR room=? ORDER BY room IS NOT NULL DESC LIMIT 1",
    )?;
    Ok(query
        .query_row([room], |r| {
            Ok(SharingSettings {
                share_version: r.get(0)?,
                overridden: r.get(1)?,
            })
        })
        .optional()?
        .unwrap_or_default())
}

pub(super) fn shared_version(db: &Connection, room: &str) -> Result<Option<&'static str>> {
    Ok(sharing_settings(db, Some(room))?
        .share_version
        .then_some(env!("CARGO_PKG_VERSION")))
}

pub fn settings(name: Option<&str>, change: Option<VersionSetting>) -> Result<Value> {
    let mut db = store::open()?;
    let tx = if change.is_some() {
        db.transaction_with_behavior(TransactionBehavior::Immediate)?
    } else {
        db.transaction()?
    };
    if let Some(room) = name {
        require_hosted(&tx, room)?;
    }
    match change {
        Some(VersionSetting::Inherit) => {
            let room = name.context("inherit requires a local consortium name")?;
            tx.execute("DELETE FROM sharing_settings WHERE room=?", [room])?;
        }
        Some(value) => {
            tx.execute(
                "INSERT INTO sharing_settings(room,share_version) VALUES(?,?)
                 ON CONFLICT DO UPDATE SET share_version=excluded.share_version",
                params![name, matches!(value, VersionSetting::On)],
            )?;
        }
        None => {}
    }
    let settings = sharing_settings(&tx, name)?;
    tx.commit()?;
    Ok(json!({
        "name": name,
        "share_version": settings.share_version,
        "source": if settings.overridden { "consortium" } else { "host" },
    }))
}

pub fn share(name: &str, out: &Path, kind: &str, label: Option<&str>) -> Result<Value> {
    if let Some(label) = label {
        ensure!(
            !label.trim().is_empty() && label.len() <= 128 && !label.chars().any(char::is_control),
            "expected a public observer label of 1-128 bytes"
        );
    }
    let mut db = store::open()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_hosted(&tx, name)?;
    let key = random_key()?;
    tx.execute(
        "INSERT INTO grants(room,kind,digest,label) VALUES(?,?,?,?)",
        params![name, kind, &Sha256::digest(&key)[..], label],
    )?;
    let id = tx.last_insert_rowid();
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(out).context("choose a new credential file")?;
    #[cfg(windows)]
    ensure!(
        crate::platform::private_file(out)?,
        "use a directory with private permissions"
    );
    writeln!(file, "{key}")?;
    file.sync_all()?;
    tx.commit()?;
    Ok(json!({"shared":name,"id":id,"kind":kind,"file":out}))
}

pub fn shares() -> Result<Value> {
    store::list(
        &store::open()?,
        "SELECT json_patch(json_object('name',room,'id',id,'kind',kind,'created',created),
                           json_object('label',label)) FROM grants ORDER BY room,id",
        [],
    )
}

pub fn revoke(name: &str, id: Option<i64>) -> Result<Value> {
    let mut db = store::open()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let count = retire(&tx, name, id)?;
    tx.commit()?;
    Ok(json!({"name":name,"revoked":count}))
}

fn retire(db: &Connection, room: &str, id: Option<i64>) -> Result<usize> {
    let mut q = db.prepare(
        "SELECT m.id FROM members m JOIN grants g
         ON m.room=g.room AND m.session GLOB ('@'||g.id||':*')
         WHERE m.active AND g.room=?1 AND (?2 IS NULL OR g.id=?2)",
    )?;
    let members = q
        .query_map(params![room, id], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for m in members {
        store::retire(db, m)?;
    }
    let n = db.execute(
        "DELETE FROM grants WHERE room=?1 AND (?2 IS NULL OR id=?2)",
        params![room, id],
    )?;
    ensure!(n > 0, "no matching grant");
    Ok(n)
}

pub(super) struct Grant {
    pub id: i64,
    pub room: String,
    pub kind: String,
}

pub(super) fn authenticate(db: &Connection, key: &str) -> Result<Option<Grant>> {
    if !valid_key(key) {
        return Ok(None);
    }
    Ok(db
        .query_row(
            "SELECT id,room,kind FROM grants WHERE digest=?",
            [&Sha256::digest(key)[..]],
            |r| {
                Ok(Grant {
                    id: r.get(0)?,
                    room: r.get(1)?,
                    kind: r.get(2)?,
                })
            },
        )
        .optional()?)
}

impl Grant {
    pub fn can_observe(&self) -> bool {
        matches!(self.kind.as_str(), "observer" | "observer+human")
    }

    pub fn can_participate(&self) -> bool {
        matches!(self.kind.as_str(), "human" | "observer+human")
    }

    // Distinct from a native harness session, even if both devices have
    // identical IDs. The host's local workers never claim an @harness job.
    pub fn address(&self, handle: &str) -> String {
        format!("@{}:{handle}", self.id)
    }

    pub(super) fn cancel_missing(&self, db: &Connection, handle: &str) -> Result<()> {
        db.execute(
            "INSERT OR IGNORE INTO cancelled_joins(grant_id,handle) VALUES(?,?)",
            params![self.id, handle],
        )?;
        Ok(())
    }

    fn participant(
        &self,
        db: &Transaction<'_>,
        handle: &str,
        harness: &str,
        cmd: Command,
    ) -> Result<Value> {
        let sid = self.address(handle);
        let h = format!("@{harness}");
        if let Command::List = cmd {
            let n: i64 = db.query_row(
                "SELECT count(*) FROM members WHERE active AND room=?",
                [&self.room],
                |r| r.get(0),
            )?;
            return Ok(json!([{"name":self.room,"members":n}]));
        }
        if let Command::Join { name, alias, .. } = &cmd {
            ensure!(*name == self.room, "unknown consortium");
            if self.kind == "machine" {
                ensure!(!db.query_row("SELECT EXISTS(SELECT 1 FROM cancelled_joins WHERE grant_id=? AND handle=?)",
                    params![self.id,handle],|r|r.get::<_,bool>(0))?,"membership unavailable");
                // A join response may have been lost. Never resurrect a
                // membership that was subsequently removed or left.
                if let Some((previous, old, active)) = db
                    .query_row(
                        "SELECT alias,harness,active FROM members WHERE session=?",
                        [&sid],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, bool>(2)?,
                            ))
                        },
                    )
                    .optional()?
                {
                    ensure!(
                        active && previous == *alias && old == h,
                        "membership unavailable"
                    );
                    return Ok(json!({"joined":self.room,"alias":alias}));
                }
            }
        } else {
            ensure!(!matches!(cmd, Command::Create { .. }), "unsupported action");
            let member: i64 = db
                .query_row(
                    "SELECT id FROM members
                 WHERE session=? AND room=? AND active AND harness=?",
                    params![sid, self.room, h],
                    |r| r.get(0),
                )
                .optional()?
                .context("session has not joined this consortium")?;
            // A machine fetch must arrive intact before the client can ACK.
            // Manual callers have no second process to confirm the fetch.
            if self.kind == "machine"
                && let Command::Inbox { id: Some(id), page } = cmd
            {
                return store::inbox_item(db, member, id, page);
            }
        }
        let mut result = store::execute_in(db, Some((&sid, &h)), cmd)?;
        if result.get("session").is_some() {
            result["session"] = json!(if self.kind == "manual" {
                "manual"
            } else {
                "remote"
            });
        }
        Ok(result)
    }

    pub fn machine(&self, db: &Transaction<'_>, req: &Value) -> Result<Value> {
        let op = req["op"].as_str().context("missing operation")?;
        if self.kind == "invite" && op == "connect" {
            let key = random_key()?;
            db.execute(
                "UPDATE grants SET kind='machine',digest=? WHERE id=?",
                params![&Sha256::digest(&key)[..], self.id],
            )?;
            return Ok(json!({"key":key,"name":self.room}));
        }
        ensure!(self.kind == "machine", "expected a machine grant");
        match op {
            "resume" => sync::resume(db, self, req),
            "disconnect" => {
                sync::record_departure(db, self, None, req)?;
                retire(db, &self.room, Some(self.id))?;
                Ok(json!({"disconnected":true}))
            }
            "sync" => sync::offer(db, self, req),
            "call" => {
                let handle = req["handle"]
                    .as_str()
                    .filter(|h| valid_key(h))
                    .context("invalid handle")?;
                let h = req["harness"].as_str().context("missing harness")?;
                store::validate(h)?;
                let mut args = req["args"].clone();
                if args["action"] == "join" {
                    args["name"] = json!(self.room);
                }
                if args["action"] == "leave" {
                    sync::record_departure(db, self, Some(handle), req)?;
                }
                if matches!(args["action"].as_str(), Some("leave" | "whoami"))
                    && store::membership(db, &self.address(handle))?.is_none()
                {
                    self.cancel_missing(db, handle)?;
                    return Ok(json!({"inactive":true}));
                }
                let command = actions::parse(&args, actions::Access::Participant)?;
                let ack_id = ack::target(&command);
                let mut result = self.participant(db, handle, h, command)?;
                if let Some(members) = actions::legacy_members(&args, &mut result) {
                    return Ok(members);
                }
                if let Some(id) = ack_id {
                    let member = store::membership(db, &self.address(handle))?
                        .context("no such participant")?;
                    let receipt = ack::record(db, member, id, &req["notification"])?;
                    if args["action"] == "ack" {
                        return Ok(receipt);
                    }
                    result["ack"] = receipt;
                }
                Ok(result)
            }
            _ => bail!("unsupported operation"),
        }
    }

    pub fn manual(&self, db: &Transaction<'_>, cmd: Command) -> Result<Value> {
        ensure!(self.kind == "manual", "manual credential required");
        self.participant(db, "manual", "manual", cmd)
    }

    // A viewer acts only for its grant's one manual inbox. The public ID is
    // a precondition, never a way to choose another participant. A stale tab
    // must not send, acknowledge or leave on behalf of a later membership.
    pub fn participate(&self, db: &Transaction<'_>, req: &Value) -> Result<Value> {
        ensure!(self.can_participate(), "participation not granted");
        let address = self.address("human");
        if req["action"] == "join" {
            ensure!(
                req.get("name").is_none() || req["name"] == self.room,
                "unknown consortium"
            );
            let alias = req["alias"].as_str().context("expected alias")?;
            store::insert_human(db, &address, &self.room, alias)?;
        }
        let current = db
            .query_row(
                "SELECT public_id,alias FROM members
                 WHERE session=? AND room=? AND active AND member_kind='human'",
                params![address, self.room],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        let (member, alias) = current.unzip();
        if matches!(req["action"].as_str(), Some("whoami" | "join")) {
            return Ok(json!({"consortium":self.room,"alias":alias,"member_id":member}));
        }
        let cmd = actions::parse(req, actions::Access::Manual)?;
        let id = req["member_id"]
            .as_str()
            .context("expected member_id from whoami")?;
        ensure!(
            member.as_deref() == Some(id),
            "membership changed; check whoami"
        );
        if let Command::Members { observers } = cmd {
            return store::observation::recipients(db, &self.room, observers);
        }
        // A draft can outlive a rename or a leave/rejoin. Bind the selection
        // to the alias and the membership in the same transaction as the send.
        if let Command::Send { alias, .. } = &cmd {
            let target = req["to_id"]
                .as_str()
                .context("expected to_id from members")?;
            let current: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM members
                 WHERE public_id=? AND room=? AND alias=? AND active)",
                params![target, self.room, alias],
                |row| row.get(0),
            )?;
            ensure!(current, "recipient changed; select a current member");
        }
        self.participant(db, "human", "manual", cmd)
    }

    // Both MCP transports commit only a successful tool call. Discovery,
    // notifications and failed calls drop the transaction without a write.
    pub fn mcp(
        &self,
        tx: Transaction<'_>,
        req: &Value,
        transport: mcp::Transport,
    ) -> Option<Value> {
        mcp::respond(req, transport, actions::Access::Manual, |cmd| {
            let result = self.manual(&tx, cmd)?;
            tx.commit()?;
            Ok(result)
        })
    }
}

pub fn manual_mcp(key: &str, req: &Value) -> Result<Option<Value>> {
    let mut db = store::open()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let grant = authenticate(&tx, key)?
        .filter(|g| g.kind == "manual")
        .context("invalid or revoked manual credential")?;
    Ok(grant.mcp(tx, req, mcp::Transport::Stdio))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_event_write_does_not_leave_a_partial_mcp_join() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        store::initialize(&mut db)?;
        db.execute("INSERT INTO rooms VALUES('work')", [])?;
        store::insert_member(&db, "codex:one", "codex", "work", "sender")?;
        db.execute_batch(
            "CREATE TEMP TRIGGER reject_event BEFORE INSERT ON messages
             BEGIN SELECT RAISE(ABORT,'could not store event'); END;",
        )?;
        let grant = Grant {
            id: 1,
            room: "work".into(),
            kind: "manual".into(),
        };
        let req = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"consortium","arguments":{"action":"join","name":"work","alias":"bot"}}});
        let answer = grant
            .mcp(db.transaction()?, &req, mcp::Transport::Stdio)
            .unwrap();
        assert_eq!(answer["result"]["isError"], true);
        assert!(store::membership(&db, &grant.address("manual"))?.is_none());
        db.execute_batch("DROP TRIGGER reject_event")?;
        let answer = grant
            .mcp(db.transaction()?, &req, mcp::Transport::Stdio)
            .unwrap();
        assert_eq!(answer["result"]["isError"], false);
        assert!(store::membership(&db, &grant.address("manual"))?.is_some());
        Ok(())
    }

    #[test]
    fn lost_join_or_receipt_responses_do_not_duplicate_or_resurrect_memberships() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        store::initialize(&mut db)?;
        let tx = db.transaction()?;
        tx.execute("INSERT INTO rooms VALUES('work')", [])?;
        store::insert_member(&tx, "codex:one", "codex", "work", "sender")?;
        let handle = random_key()?;
        let grant = Grant {
            id: 1,
            room: "work".into(),
            kind: "machine".into(),
        };
        let req = json!({"op":"call","harness":"codex","handle":handle,
            "args":{"action":"join","alias":"reader"}});
        let joined = grant.machine(&tx, &req)?;
        assert_eq!(grant.machine(&tx, &req)?, joined);
        let first = store::execute_in(
            &tx,
            Some(("codex:one", "codex")),
            Command::Send {
                alias: "reader".into(),
                body: "one".into(),
            },
        )?;
        let second = store::execute_in(
            &tx,
            Some(("codex:one", "codex")),
            Command::Send {
                alias: "reader".into(),
                body: "two".into(),
            },
        )?;
        let sync = |entry: Value| grant.machine(&tx, &json!({"op":"sync","entries":[entry]}));
        let held = sync(json!({"handle":handle,"holding":first["id"]}))?;
        assert!(held["entries"][0]["message"].is_null());
        let receipt = json!({"handle":handle,"receipt":{"id":first["id"],"state":"submitted"}});
        let next = sync(receipt.clone())?;
        assert_eq!(next["entries"][0]["message"]["id"], second["id"]);
        assert_eq!(sync(receipt)?, next);
        assert!(store::claim_in(&tx, "codex", None)?.is_none());
        let member = store::membership(&tx, &grant.address(&handle))?.unwrap();
        store::retire(&tx, member)?;
        assert!(grant.machine(&tx, &req).is_err());
        assert_eq!(
            sync(json!({"handle":handle}))?["entries"][0]["active"],
            false
        );
        Ok(())
    }
}
