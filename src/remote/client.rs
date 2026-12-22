use super::{random_key, read_key, valid_key};
use crate::{Command, actions, store};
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
    Ok(format!("{base}/v1/link"))
}

// A host rejection is different from a timeout after a successful write.
// Only a definite rejection permits releasing a local join reservation.
#[derive(Debug)]
struct Rejected(String);
impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "remote: {}", self.0)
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
        .map_err(|_| {
            anyhow::anyhow!(
                "cannot confirm remote request; check connection and history before retrying"
            )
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
                bail!(Rejected(
                    message
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(180)
                        .collect()
                ));
            }
            Ok(result)
        }
        401 => bail!("invalid or revoked grant; check the server and invitation"),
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
        let reply = link
            .post(&json!({"op":"disconnect"}))
            .context("use --forget only if the host cannot be reached or the grant was revoked")?;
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
    pub fn member(&self) -> i64 {
        self.member
    }
    pub fn execute(self, db: &mut Connection, cmd: Command) -> Result<Value> {
        let args = actions::encode(&cmd)?;
        let result = self
            .link
            .post(&json!({"op":"call","handle":self.handle,"harness":self.harness,"args":args}));
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            store::membership(&tx, &self.sid)? == Some(self.member),
            "membership changed during remote request"
        );
        let value = match result {
            Err(e) => {
                if matches!(cmd, Command::Join { .. }) && e.is::<Rejected>() {
                    store::deactivate(&tx, self.member)?;
                    tx.commit()?;
                }
                if matches!(cmd, Command::Join { .. }) && !e.is::<Rejected>() {
                    return Err(e.context(
                        "join unconfirmed; check whoami or repeat the same join when reconnected",
                    ));
                }
                return Err(e);
            }
            Ok(v) => v,
        };
        match cmd {
            Command::Join { .. } => {
                ensure!(value["joined"].is_string(), "join was not confirmed");
                ensure!(value["alias"].is_string(), "missing remote alias");
            }
            Command::Leave => {
                store::deactivate(&tx, self.member)?;
            }
            _ => (),
        }
        tx.execute(
            "UPDATE bindings SET joining=0 WHERE member=? AND joining=1",
            [self.member],
        )?;
        tx.commit()?;
        if matches!(cmd, Command::Whoami) {
            return Ok(
                json!({"session":self.sid,"consortium":self.link.name,"alias":value["alias"]}),
            );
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
            "https://example.org/cstm/v1/link"
        );
        assert!(endpoint("http://127.0.0.1:7477").is_ok());
        assert!(endpoint("http://[::1]:7477").is_ok());
    }
}
