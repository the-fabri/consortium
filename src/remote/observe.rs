//! Observer connections are independent of the owner's optional human
//! membership. A live, room-scoped stream is required even for history.
use super::host::{Grant, shared_version};
use crate::{
    message::Page,
    store::{self, observation},
};
use anyhow::{Context, Result, bail, ensure};
use axum::{
    Json,
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use futures_util::{StreamExt, stream};
use rusqlite::{Connection, Transaction, params};
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    time::{Duration, Instant},
};
use tokio::{sync::watch, task::spawn_blocking};
use uuid::Uuid;

const POLL: Duration = Duration::from_millis(300);
const RENEW: Duration = Duration::from_secs(8);
const TTL: i64 = 30;

fn active(db: &Connection, grant: &Grant, connection: &str) -> Result<()> {
    let valid: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM live_observers WHERE room=? AND grant_id=? AND uuid=?)",
        params![grant.room, grant.id, connection],
        |r| r.get(0),
    )?;
    ensure!(valid, "open an observation stream with this credential");
    Ok(())
}

pub(super) fn request(
    tx: &Transaction<'_>,
    grant: Grant,
    req: &Value,
    stop: watch::Receiver<bool>,
) -> Result<Response> {
    ensure!(grant.can_observe(), "observation not granted");
    match req["action"].as_str() {
        Some("stream") => {
            let after = match req.get("after") {
                None | Some(Value::Null) => None,
                Some(value) => Some(value.as_str().context("expected a stream cursor")?),
            };
            let (stream, initial) = Observation::open(tx, grant, after, stop)?;
            Ok(stream.serve(initial))
        }
        Some("history" | "snapshot") => {
            let connection = req["connection"].as_str().context("expected connection")?;
            active(tx, &grant, connection)?;
            let result = if req["action"] == "history" {
                observation::history(tx, &grant.room, Page::parse(req)?)?
            } else {
                snapshot(
                    tx,
                    &grant,
                    connection,
                    false,
                    shared_version(tx, &grant.room)?,
                )?
            };
            Ok(Json(result).into_response())
        }
        _ => bail!("expected stream, snapshot or history"),
    }
}

fn with_version(mut data: Value, version: Option<&str>) -> Value {
    if let Some(version) = version {
        data["server_version"] = json!(version);
    }
    data
}

fn snapshot(
    db: &Connection,
    grant: &Grant,
    connection: &str,
    reset: bool,
    version: Option<&str>,
) -> Result<Value> {
    let mut data = observation::snapshot(db, &grant.room)?;
    data["connection"] = json!(connection);
    data["can_participate"] = json!(grant.can_participate());
    data["reset"] = json!(reset);
    Ok(with_version(data, version))
}

struct Observation {
    grant: Grant,
    id: String,
    cursor: String,
    count: i64,
    version: Option<&'static str>,
    renewed: Instant,
    stop: watch::Receiver<bool>,
}

impl Observation {
    fn open(
        tx: &Transaction<'_>,
        grant: Grant,
        after: Option<&str>,
        stop: watch::Receiver<bool>,
    ) -> Result<(Self, Event)> {
        let id = Uuid::new_v4().to_string();
        tx.execute(
            "DELETE FROM observer_connections WHERE expires<=unixepoch()",
            [],
        )?;
        tx.execute(
            "INSERT INTO observer_connections(uuid,grant_id,expires) VALUES(?,?,unixepoch()+?)",
            params![id, grant.id, TTL],
        )?;
        // Even an empty room needs a resume position. Opening and taking
        // the initial snapshot share the transaction that checked the key.
        tx.execute(
            "INSERT INTO observer_changes(room,event) SELECT ?1,'start'
             WHERE NOT EXISTS(SELECT 1 FROM observer_changes WHERE room=?1)",
            [&grant.room],
        )?;
        let count = observation::count(tx, &grant.room)?;
        let version = shared_version(tx, &grant.room)?;
        let (event, data) = if let Some(cursor) = after
            && observation::position(tx, &grant.room, cursor)?.is_some()
        {
            (
                "ready",
                with_version(
                    json!({
                        "name": grant.room, "connection": id, "cursor": cursor,
                        "observer_count": count, "can_participate": grant.can_participate(),
                    }),
                    version,
                ),
            )
        } else {
            (
                "snapshot",
                snapshot(tx, &grant, &id, after.is_some(), version)?,
            )
        };
        let cursor = data["cursor"]
            .as_str()
            .context("missing cursor")?
            .to_owned();
        let first = Event::default().event(event).id(&cursor).json_data(data)?;
        Ok((
            Self {
                grant,
                id,
                cursor,
                count,
                version,
                renewed: Instant::now(),
                stop,
            },
            first,
        ))
    }

    // Resolve and authorize at most one event per poll. Never wait for a
    // network read or a slow SSE consumer with a SQLite transaction open.
    fn poll(&mut self, db: &mut Connection) -> Result<Option<Event>> {
        let tx = db.transaction()?;
        if self.renewed.elapsed() >= RENEW {
            tx.execute(
                "UPDATE observer_connections SET expires=unixepoch()+?
                 WHERE uuid=? AND grant_id=? AND expires>unixepoch()",
                params![TTL, self.id, self.grant.id],
            )?;
            self.renewed = Instant::now();
        }
        active(&tx, &self.grant, &self.id)?;
        let event = self.read(&tx)?;
        tx.commit()?;
        Ok(event)
    }

    fn read(&mut self, db: &Connection) -> Result<Option<Event>> {
        let room = &self.grant.room;
        let version = shared_version(db, room)?;
        let Some(position) = observation::position(db, room, &self.cursor)? else {
            self.version = version;
            let data = snapshot(db, &self.grant, &self.id, true, version)?;
            self.cursor = data["cursor"]
                .as_str()
                .context("missing cursor")?
                .to_owned();
            self.count = data["observer_count"].as_i64().context("missing count")?;
            return Ok(Some(
                Event::default()
                    .event("snapshot")
                    .id(&self.cursor)
                    .json_data(data)?,
            ));
        };
        // Like observer counts, visibility is current connection metadata.
        // Never persist a disclosed version in replayable history.
        if version != self.version {
            self.version = version;
            return Ok(Some(
                Event::default()
                    .event("server.version")
                    .json_data(with_version(json!({}), version))?,
            ));
        }
        let count = observation::count(db, room)?;
        if count != self.count {
            self.count = count;
            return Ok(Some(
                Event::default()
                    .event("observers.changed")
                    .json_data(json!({"observer_count":count}))?,
            ));
        }
        let Some(change) = observation::next(db, room, position)? else {
            return Ok(None);
        };
        self.cursor = change.cursor;
        Ok(Some(
            Event::default()
                .event(change.event)
                .id(&self.cursor)
                .json_data(change.data)?,
        ))
    }

    fn serve(self, initial: Event) -> Response {
        let first = stream::once(async move { Ok::<_, Infallible>(initial) });
        let updates = stream::unfold((self, None), |(mut observer, mut db)| async move {
            loop {
                if *observer.stop.borrow() {
                    return None;
                }
                let result = spawn_blocking(move || -> Result<_> {
                    let mut db = match db {
                        Some(db) => db,
                        None => store::open()?,
                    };
                    let event = observer.poll(&mut db)?;
                    Ok((observer, db, event))
                })
                .await
                .ok()?
                .ok()?;
                observer = result.0;
                db = Some(result.1);
                if let Some(event) = result.2 {
                    return Some((Ok(event), (observer, db)));
                }
                tokio::select! {
                    _ = observer.stop.changed() => return None,
                    _ = tokio::time::sleep(POLL) => (),
                }
            }
        });
        let mut response = Sse::new(first.chain(updates))
            .keep_alive(KeepAlive::new().interval(RENEW))
            .into_response();
        response
            .headers_mut()
            .insert("x-accel-buffering", "no".parse().unwrap());
        response
    }
}

impl Drop for Observation {
    fn drop(&mut self) {
        // Best effort on disconnect. An expired lease never counts, even
        // after process death or a locked database during shutdown.
        let id = self.id.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let cleanup = self.stop.clone();
            runtime.spawn_blocking(move || {
                let _guard = cleanup;
                if let Ok(db) = store::open() {
                    let _ = db.execute("DELETE FROM observer_connections WHERE uuid=?", [id]);
                }
            });
        }
    }
}
