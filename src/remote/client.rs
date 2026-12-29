use super::{ack, random_key, read_key, sync, valid_key};
use crate::{Command, actions, message, store};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{net::SocketAddr, path::Path, time::Duration};

pub(super) struct Link {
    pub name: String,
    endpoint: String,
    key: String,
}

fn endpoint(url: &str) -> Result<String> {
    let base = url.trim_end_matches('/');
    let parsed: axum::http::Uri = base.parse().context("invalid server URL")?;
    ensure!(
        parsed.host().is_some()
            && !base.contains(['@', '?', '#', '\\'])
            && !base.chars().any(char::is_whitespace),
        "use an origin or URL prefix without credentials, query or fragment"
    );
    if parsed.scheme_str() != Some("https") {
        let authority = parsed
            .authority()
            .context("missing server address")?
            .as_str();
        let addr: SocketAddr = authority
            .parse()
            .context("use https:// or http://LOOPBACK_IP:PORT")?;
        ensure!(
            parsed.scheme_str() == Some("http") && addr.ip().is_loopback() && addr.port() != 0,
            "plain HTTP requires a loopback IP and port"
        );
    }
    Ok(format!("{base}/v2/link"))
}

// Only a definitely unsent or rejected first attempt can release a join
// without reconciling the handle with the host.
#[derive(Debug)]
enum Rejected {
    Unsent,
    Unauthorized,
    ByHost(String),
}
impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let reason = match self {
            Self::Unsent => "could not connect to server",
            Self::Unauthorized => "invalid or revoked grant; check the server and invitation",
            Self::ByHost(reason) => reason,
        };
        write!(f, "remote: {reason}")
    }
}
impl std::error::Error for Rejected {}

fn request(url: &str, key: &str, body: &Value) -> Result<Value> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(10)))
        .http_status_as_error(false)
        .build()
        .into();
    let mut response = agent
        .post(url)
        .header("Authorization", format!("Bearer {key}"))
        .send_json(body)
        .map_err(|error| {
            let unsent = match error {
                ureq::Error::HostNotFound
                | ureq::Error::ConnectionFailed
                | ureq::Error::Timeout(ureq::Timeout::Resolve | ureq::Timeout::Connect) => true,
                ureq::Error::Io(e) => e.kind() == std::io::ErrorKind::ConnectionRefused,
                _ => false,
            };
            if unsent {
                anyhow::Error::new(Rejected::Unsent)
            } else {
                anyhow::anyhow!(
                    "cannot confirm remote request; check connection and history before retrying"
                )
            }
        })?;
    match response.status().as_u16() {
        200 | 400 => {
            let status = response.status().as_u16();
            let result: Value = response
                .body_mut()
                .with_config()
                .limit(16 * 1024 * 1024)
                .read_json()
                .context("invalid server response; check history before retrying")?;
            if status == 400 {
                let message = result["error"]
                    .as_str()
                    .context("unconfirmed remote request")?;
                bail!(Rejected::ByHost(
                    message
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(180)
                        .collect()
                ));
            }
            Ok(result)
        }
        401 => bail!(Rejected::Unauthorized),
        status => bail!("unexpected server status {status}; check history before retrying"),
    }
}

impl Link {
    pub fn load(db: &Connection, name: &str) -> Result<Self> {
        db.query_row(
            "SELECT endpoint,credential FROM links WHERE room=?",
            [name],
            |r| {
                Ok(Self {
                    name: name.into(),
                    endpoint: r.get(0)?,
                    key: r.get(1)?,
                })
            },
        )
        .optional()?
        .context("not a registered remote consortium")
    }

    pub fn post(&self, body: &Value) -> Result<Value> {
        request(&self.endpoint, &self.key, body)
    }

    fn depart(
        &self,
        db: &mut Connection,
        member: Option<i64>,
        mut request: Value,
    ) -> Result<Value> {
        sync::prepare_departure(db, self, member, &mut request)?;
        self.post(&request).map_err(|e| {
            // A rejection such as cancellation by sync is a definite result.
            // Advising a retry could undo the user's decision to resume.
            if matches!(e.downcast_ref::<Rejected>(), Some(Rejected::ByHost(_))) {
                e
            } else if member.is_some() {
                e.context("leave unconfirmed; retry leave or sync to resume delivery")
            } else {
                e.context("disconnect unconfirmed; retry or sync to resume. Use --forget only if the host is unavailable or the grant was revoked")
            }
        })
    }

    pub fn current(&self, db: &Connection) -> Result<bool> {
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM links WHERE room=? AND credential=?)",
            params![self.name, self.key],
            |r| r.get(0),
        )?)
    }
}

pub fn connect(name: &str, server: &str, invite: &Path) -> Result<Value> {
    store::validate(name)?;
    let url = endpoint(server)?;
    let mut db = store::open()?;
    ensure!(
        !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM rooms WHERE name=?)",
            [name],
            |r| r.get::<_, bool>(0)
        )?,
        "choose an unused local name"
    );
    let invitation = read_key(invite)?;
    let response = request(&url, &invitation, &json!({"op":"connect"}))?;
    let key = response["key"]
        .as_str()
        .filter(|k| valid_key(k))
        .context("missing machine credential")?;
    let host_name = response["name"]
        .as_str()
        .context("missing consortium name")?;
    store::validate(host_name)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute("INSERT INTO rooms VALUES(?)", [name])
        .context("local name taken; revoke the consumed invitation on the host")?;
    tx.execute(
        "INSERT INTO links(room,endpoint,credential) VALUES(?,?,?)",
        params![name, url, key],
    )?;
    tx.commit()?;
    Ok(json!({"connected":name,"host_name":host_name}))
}

pub fn disconnect(name: &str, forget: bool) -> Result<Value> {
    let mut db = store::open()?;
    let link = Link::load(&db, name)?;
    if !forget {
        let reply = link.depart(&mut db, None, json!({"op":"disconnect"}))?;
        ensure!(reply["disconnected"] == true, "disconnect not confirmed");
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure!(link.current(&tx)?, "connection changed");
    tx.execute("DELETE FROM rooms WHERE name=?", [name])?;
    tx.commit()?;
    Ok(json!({"disconnected":name,"local_only":forget}))
}

pub struct Route {
    link: Link,
    member: i64,
    handle: String,
    sid: String,
    harness: String,
}

// Reserve the local session before starting a remote join. Release the write
// lock before I/O. A lost response can be recovered using the same handle.
pub fn route(db: &Connection, actor: Option<(&str, &str)>, cmd: &Command) -> Result<Option<Route>> {
    match cmd {
        Command::List | Command::Create { .. } => return Ok(None),
        Command::Delete { name, .. } | Command::Remove { name, .. } => {
            ensure!(
                !is_link(db, name)?,
                "manage this consortium on its host, or use disconnect"
            );
            return Ok(None);
        }
        _ => (),
    }
    let Some((sid, h)) = actor else {
        return Ok(None);
    };
    if let Command::Join { name, .. } = cmd {
        // A disconnect also covers sessions that have not joined yet.
        ensure!(
            !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM links WHERE room=? AND disconnecting)",
                [name],
                |r| r.get::<_, bool>(0)
            )?,
            "disconnect unconfirmed; retry disconnect or sync before joining"
        );
    }
    let binding = db
        .query_row(
            "SELECT m.room,m.id,b.handle,b.joining FROM members m JOIN bindings b ON b.member=m.id
         WHERE m.session=? AND m.active",
            [sid],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get::<_, bool>(3)?,
                ))
            },
        )
        .optional()?;
    let (room, member, handle) = if let Some((room, id, handle, joining)) = binding {
        ensure!(
            !joining || matches!(cmd, Command::Join { .. } | Command::Whoami | Command::Leave),
            "join unconfirmed; use whoami or sync to resolve it, or leave to cancel"
        );
        if let Command::Join { name, alias, .. } = cmd {
            ensure!(
                joining && *name == room,
                "session already joined a consortium"
            );
            let requested: String =
                db.query_row("SELECT requested FROM bindings WHERE member=?", [id], |r| {
                    r.get(0)
                })?;
            ensure!(
                *alias == requested,
                "retry the outstanding join with its original alias"
            );
            db.execute("UPDATE bindings SET joining=joining+1 WHERE member=?", [id])?;
        }
        (room, id, handle)
    } else if let Command::Join { name, alias, .. } = cmd {
        if !is_link(db, name)? {
            return Ok(None);
        }
        store::validate(alias)?;
        let handle = random_key()?;
        // The authoritative alias lives on the host and can change while
        // disconnected. Use the unique handle for the local queue.
        db.execute(
            "INSERT INTO members(room,session,harness,alias) VALUES(?,?,?,?)",
            params![name, sid, h, handle],
        )
        .context("session already joined a consortium")?;
        let id = db.last_insert_rowid();
        db.execute(
            "INSERT INTO bindings(member,handle,requested) VALUES(?,?,?)",
            params![id, handle, alias],
        )?;
        (name.clone(), id, handle)
    } else {
        return Ok(None);
    };
    Ok(Some(Route {
        link: Link::load(db, &room)?,
        member,
        handle,
        sid: sid.into(),
        harness: h.into(),
    }))
}

fn is_link(db: &Connection, room: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM links WHERE room=?)",
        [room],
        |r| r.get(0),
    )?)
}

impl Route {
    // Keep the CLI's unpaged array result. Each HTTP call is bounded and
    // rechecks the grant, membership and history peer on the original host.
    fn fetch_all(&self, mut request: Value) -> Result<Value> {
        request["args"]["limit"] = json!(message::PAGE_SIZE);
        let mut all = Vec::new();
        let mut seen = std::collections::HashSet::new();
        loop {
            let mut result = self.link.post(&request)?;
            let rows = result
                .get_mut("items")
                .and_then(Value::as_array_mut)
                .filter(|rows| rows.len() <= usize::from(message::PAGE_SIZE))
                .context("invalid message page")?;
            for row in &*rows {
                ensure!(
                    seen.insert(message::id(&row["id"])?),
                    "duplicate message in remote history"
                );
            }
            let last = rows.last().map(|row| row["id"].clone());
            all.append(rows);
            let next = message::optional(&result["next"])?;
            if request["args"]["through"].is_null() {
                request["args"]["through"] = result["through"].clone();
            }
            ensure!(
                request["args"]["through"] == result["through"],
                "remote history changed"
            );
            if let Some(next) = next {
                ensure!(
                    last == Some(json!(next)) && message::id(&result["through"])? != next,
                    "invalid next page"
                );
                request["args"]["after"] = json!(next);
            } else {
                ensure!(
                    last.unwrap_or(Value::Null) == result["through"],
                    "incomplete message page"
                );
                return Ok(Value::Array(all));
            }
        }
    }

    pub fn member(&self) -> i64 {
        self.member
    }
    pub fn execute(self, db: &mut Connection, cmd: Command) -> Result<Value> {
        let mut result = self.call(db, &cmd)?;
        match cmd {
            Command::Members { observers: true } => {
                ensure!(
                    result["observers"].is_array(),
                    "host does not support observer details"
                );
            }
            Command::Inbox { id: Some(id), .. } => {
                let rows = result
                    .as_array_mut()
                    .filter(|a| a.len() <= 1)
                    .context("invalid inbox item")?;
                if let Some(item) = rows.first_mut() {
                    ensure!(message::id(&item["id"])? == id, "mismatched inbox item");
                    if item["kind"] == "dm" {
                        ensure!(item["body"].is_string(), "missing DM body");
                        // A lost fetch must not acknowledge an unseen DM. Use
                        // the original binding for both calls, even on rejoin.
                        let receipt = self.call(db, &Command::Ack { id })?;
                        // The original body may only be returned to the same
                        // membership, including after a deferred local write.
                        self.ensure_current(db)?;
                        item["acknowledged_at"] = receipt["acknowledged_at"].clone();
                        if let Some(note) = receipt.get("warning") {
                            item["warning"] = note.clone();
                        }
                        if let Some(state) = receipt.get("state") {
                            item["state"] = state.clone();
                        }
                    }
                }
            }
            Command::Inbox { id: None, .. } => ack::mark_pending(db, self.member, &mut result)?,
            Command::Ack { .. } => {
                result
                    .as_object_mut()
                    .context("invalid ACK")?
                    .remove("state");
            }
            Command::Receipt { id } => {
                ensure!(message::id(&result["id"])? == id, "mismatched receipt");
                let state = result["state"].as_str().context("missing delivery state")?;
                let at = result
                    .get("acknowledged_at")
                    .filter(|at| at.is_null() || at.is_i64())
                    .context("invalid receipt time")?;
                // Keep the same narrow result even if a host adds more fields.
                result = json!({"id":id,"state":state,"acknowledged_at":at});
            }
            _ => (),
        }
        Ok(result)
    }

    fn call(&self, db: &mut Connection, cmd: &Command) -> Result<Value> {
        let args = actions::encode(cmd)?;
        let mut request =
            json!({"op":"call","handle":self.handle,"harness":self.harness,"args":args});
        let ack_id = ack::target(cmd);
        if let Some(id) = ack_id {
            request["notification"] = json!(ack::prepare(db, &self.link, self.member, id)?);
        }
        let result = match cmd {
            Command::Leave => self.link.depart(db, Some(self.member), request),
            Command::Inbox { id: None, page } | Command::History { page, .. }
                if !page.requested() =>
            {
                self.fetch_all(request)
            }
            _ => self.link.post(&request),
        };
        if let Some(id) = ack_id {
            return self.settle_ack(db, id, matches!(cmd, Command::Reply { .. }), result);
        }
        let changes_binding =
            matches!(cmd, Command::Whoami | Command::Leave | Command::Join { .. });
        let tx = if changes_binding {
            db.transaction_with_behavior(TransactionBehavior::Immediate)?
        } else {
            db.transaction()?
        };
        self.ensure_current(&tx)?;
        let value = match result {
            Err(e) if matches!(cmd, Command::Join { .. }) => {
                if e.is::<Rejected>() {
                    // A late refusal cannot undo a successful join (joining=0).
                    let remaining = tx
                        .query_row(
                            "UPDATE bindings SET joining=joining-1
                         WHERE member=? AND joining>0 RETURNING joining",
                            [self.member],
                            |r| r.get::<_, i64>(0),
                        )
                        .optional()?;
                    if remaining == Some(0) {
                        store::deactivate(&tx, self.member)?;
                    }
                    tx.commit()?;
                    if remaining.is_none_or(|n| n == 0) {
                        return Err(e);
                    }
                }
                return Err(e.context(
                    "join unconfirmed; check whoami or sync when reconnected, repeat the original join, or leave to cancel",
                ));
            }
            Err(e) => return Err(e),
            Ok(v) => v,
        };
        if value["inactive"] == true && matches!(cmd, Command::Whoami | Command::Leave) {
            let alias: String = tx.query_row(
                "SELECT requested FROM bindings WHERE member=?",
                [self.member],
                |r| r.get(0),
            )?;
            store::deactivate(&tx, self.member)?;
            tx.commit()?;
            if matches!(cmd, Command::Leave) {
                return Ok(json!({"left":alias}));
            }
            bail!("no remote membership; released the local reservation");
        }
        match cmd {
            Command::Join { .. } => {
                ensure!(value["joined"].is_string(), "join was not confirmed");
                ensure!(value["alias"].is_string(), "missing remote alias");
            }
            Command::Leave => {
                ensure!(value["left"].is_string(), "leave not confirmed");
                tx.execute(
                    "UPDATE inbound SET reported=1 WHERE member=?",
                    [self.member],
                )?;
                store::deactivate(&tx, self.member)?;
            }
            _ => (),
        }
        if changes_binding {
            tx.execute(
                "UPDATE bindings SET joining=0 WHERE member=? AND joining<>0",
                [self.member],
            )?;
        }
        tx.commit()?;
        if matches!(cmd, Command::Whoami) {
            return Ok(
                json!({"session":self.sid,"consortium":self.link.name,"alias":value["alias"]}),
            );
        }
        Ok(value)
    }
    fn ensure_current(&self, db: &Connection) -> Result<()> {
        ensure!(
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM members WHERE active AND session=? AND id=?)",
                params![self.sid, self.member],
                |r| r.get::<_, bool>(0)
            )?,
            "membership changed during remote request"
        );
        Ok(())
    }

    fn settle_ack(
        &self,
        db: &mut Connection,
        id: uuid::Uuid,
        replying: bool,
        result: Result<Value>,
    ) -> Result<Value> {
        let uncertain = || {
            if replying {
                format!(
                    "reply may have been sent. Check history before retrying. Use ack {id} to confirm receipt without sending another reply"
                )
            } else {
                format!(
                    "ACK unconfirmed. Reopen with inbox --id {id} or retry ack {id} if you already saw the DM"
                )
            }
        };
        let mut value = match result {
            Err(e) if e.is::<Rejected>() => {
                return Err(match ack::settle(db, self.member, &self.handle, id, None) {
                    Ok(ack::Settlement::Applied) => e,
                    Ok(ack::Settlement::Deferred) => e.context(format!(
                        "request rejected. Run cstm sync {} to record this refusal locally for {id}",
                        self.link.name
                    )),
                    Err(local) => e.context(format!(
                        "request rejected. Failed to release hold for {id}: {local:#}. Reopen the DM with inbox --id {id} to acknowledge it"
                    )),
                });
            }
            Err(e) => return Err(e.context(uncertain())),
            Ok(v) => v,
        };
        let receipt = if replying { &value["ack"] } else { &value };
        let at = ack::receipt_time(id, receipt).with_context(uncertain)?;
        let saved = if replying {
            let sent = message::id(&value["id"]).with_context(uncertain)?;
            value.as_object_mut().unwrap().remove("ack");
            format!("host saved reply {sent}. Do not resend")
        } else {
            format!("host acknowledged {id}")
        };
        // The host has committed. From here on a local failure can only
        // generate a warning, never turn that success into a retryable error.
        match ack::settle(db, self.member, &self.handle, id, Some(at)) {
            Ok(ack::Settlement::Applied) => (),
            Ok(ack::Settlement::Deferred) => {
                value["warning"] = json!(format!(
                    "{saved}. Run cstm sync {} to finish local delivery bookkeeping",
                    self.link.name
                ))
            }
            Err(e) => {
                value["warning"] = json!(format!(
                    "{saved}. Could not save local receipt: {e:#}. Retry ack {id}"
                ))
            }
        }
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_endpoints_require_tls_except_for_explicit_loopback_tunnels() {
        for invalid in [
            "http://example.org:80",
            "http://192.0.2.1:8000",
            "https://name@example.org",
            "https://example.org/?token=x",
            "https://example.org/#part",
            "http://127.0.0.1:1@example.org",
            "http://[::]:8000",
            "http://127.0.0.1:0",
            "file:///tmp/service",
        ] {
            assert!(endpoint(invalid).is_err(), "{invalid}");
        }
        assert_eq!(
            endpoint("https://example.org/cstm/").unwrap(),
            "https://example.org/cstm/v2/link"
        );
        assert!(endpoint("http://127.0.0.1:7477").is_ok());
        assert!(endpoint("http://[::1]:7477").is_ok());
    }
}
