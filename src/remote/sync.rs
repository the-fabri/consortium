//! The host keeps the head of each inbox pending until a terminal receipt.
//! A client imports each (membership, host ID) once. Losing either HTTP
//! response can repeat an offer or receipt, never the local delivery.
use super::{ack, client::Link, host::Grant, valid_key};
use crate::{message, store};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const BATCH: usize = 16;

// A v1 client can have one unconfirmed delivery per membership. Only compare
// its old queue position with the current head, never accept a numeric lookup
// or receipt. Identical messages sent in the same second are still distinct.
fn prior_offer(handle: &str, row: i64) -> String {
    format!("{:x}", Sha256::digest(format!("v1:{handle}:{row}")))
}

fn record(db: &Connection, member: i64, receipt: &Value, leaving: bool) -> Result<()> {
    if receipt.is_null() {
        return Ok(());
    }
    let id = message::id(&receipt["id"])?;
    let state = receipt["state"]
        .as_str()
        .filter(|s| {
            matches!(*s, "unknown" | "submitted" | "rejected") || (leaving && *s == "cancelled")
        })
        .context("invalid receipt state")?;
    if state == "rejected" {
        ensure!(
            ack::timestamp(db, member, id)?.is_some(),
            "a refusal before ACK must be retried"
        );
    }
    // A pending offer with a committed ACK is waiting for an in-flight
    // send. If it returned to pending before departure, the harness
    // definitively refused it while the ACK response was missing.
    let state = if state == "cancelled" && ack::timestamp(db, member, id)?.is_some() {
        "rejected"
    } else {
        state
    };
    db.execute(
        "UPDATE messages SET state=? WHERE recipient=? AND uuid=? AND state='pending'",
        params![state, member, id.to_string()],
    )?;
    Ok(())
}

pub(super) fn offer(db: &Connection, grant: &Grant, req: &Value) -> Result<Value> {
    let entries = req["entries"]
        .as_array()
        .filter(|v| v.len() <= BATCH)
        .context("invalid batch")?;
    let mut result = Vec::new();
    for item in entries {
        let handle = item["handle"]
            .as_str()
            .filter(|h| valid_key(h))
            .context("invalid handle")?;
        let member = store::membership(db, &grant.address(handle))?;
        let Some(member) = member else {
            if item["resolve"] == true {
                grant.cancel_missing(db, handle)?;
            }
            result.push(json!({"handle":handle,"active":false}));
            continue;
        };
        record(db, member, &item["receipt"], false)?;
        // Don't download the same body on every poll while the harness
        // is offline. Test the ID after selecting the head to preserve FIFO.
        let holding = message::optional(&item["holding"])?;
        let head: Option<(i64, String)> = db
            .query_row(
                "SELECT id,payload FROM entries WHERE id=(
                SELECT id FROM messages WHERE recipient=?1 AND state='pending' ORDER BY id LIMIT 1
             ) AND uuid IS NOT ?2 AND NOT EXISTS(
                 SELECT 1 FROM acknowledgements a WHERE a.recipient=?1 AND a.uuid=entries.uuid
             )",
                params![member, holding.map(|id| id.to_string())],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let mut response = json!({"handle":handle,"active":true});
        if let Some(id) = holding
            && let Some(at) = ack::timestamp(db, member, id)?
        {
            response["ack"] = json!({"id":id,"acknowledged_at":at});
        }
        if let Some((row, payload)) = head {
            db.execute(
                "UPDATE messages SET offered=1 WHERE id=? AND NOT offered",
                [row],
            )?;
            if let Some(prior) = item["prior"].as_str() {
                response["resume"] = json!(prior_offer(handle, row) == prior);
            }
            response["message"] = serde_json::from_str(&payload)?;
        }
        result.push(response);
    }
    Ok(json!({"entries":result}))
}

pub fn links(db: &Connection) -> Result<Vec<String>> {
    let mut q = db.prepare(
        "SELECT DISTINCT l.room FROM links l JOIN participants m ON l.room=m.room
         WHERE m.harness<>'manual'",
    )?;
    Ok(q.query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn import(db: &Connection, member: i64, msg: &Value) -> Result<usize> {
    let id = message::id(&msg["id"])?;
    let parent = message::optional(&msg["reply_to"])?;
    let body = msg["body"]
        .as_str()
        .filter(|s| s.len() <= 65536)
        .context("invalid message body")?;
    let author = msg["from"].as_str().context("missing author")?;
    let target = msg["to"].as_str().context("missing recipient")?;
    store::validate(author)?;
    store::validate(target)?;
    let kind = msg["kind"]
        .as_str()
        .filter(|s| {
            matches!(
                *s,
                "dm" | "member.joined" | "member.renamed" | "member.left"
            )
        })
        .context("unknown message kind")?;
    let created = msg["created"].as_i64().context("missing creation date")?;
    // A sync response can predate a confirmed ACK, even when this is the
    // first offer. Never enqueue that stale copy. An unconfirmed ACK still
    // permits import, but blocks claims until confirmed or rejected.
    if ack::timestamp(db, member, id)?.is_some() {
        return Ok(0);
    }
    // Local rows are private worker jobs. The sender lives only on the host.
    let n = db.execute(
        "INSERT INTO messages(sender,recipient,author,target,kind,body,reply_to,state,created,uuid)
       VALUES(?1,?1,?2,?3,?4,?5,?6,'pending',?7,?8)
       ON CONFLICT(recipient,uuid) DO NOTHING",
        params![
            member,
            author,
            target,
            kind,
            body,
            parent.map(|id| id.to_string()),
            created,
            id.to_string()
        ],
    )?;
    if n == 1 {
        db.execute(
            "INSERT INTO inbound(local_id,member) VALUES(?,?)",
            params![db.last_insert_rowid(), member],
        )?;
    }
    Ok(n)
}

pub fn sync(name: &str) -> Result<Value> {
    transfer(name, true, || false)
}

pub(crate) fn sync_until(name: &str, stopping: impl Fn() -> bool) -> Result<Value> {
    transfer(name, false, stopping)
}

struct Binding {
    member: i64,
    handle: String,
    joining: bool,
    departure: Option<i64>,
}

impl Binding {
    fn entry(&self, db: &Connection) -> Result<Value> {
        let outstanding = db.query_row(
            "SELECT m.uuid,m.state,i.legacy_id FROM inbound i JOIN messages m ON i.local_id=m.id
             WHERE i.member=? AND NOT i.reported ORDER BY i.local_id LIMIT 1",
            [self.member],
            |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<i64>>(2)?)),
        ).optional()?;
        let mut entry = json!({"handle":self.handle});
        if self.joining {
            entry["resolve"] = json!(true);
        }
        if let Some((id, state, legacy)) = outstanding {
            if let Some(row) = legacy {
                entry["prior"] = json!(prior_offer(&self.handle, row));
            } else if matches!(state.as_str(), "unknown" | "submitted" | "rejected") {
                entry["receipt"] = json!({"id":id,"state":state});
            } else {
                entry["holding"] = json!(id);
            }
        }
        Ok(entry)
    }
}

// A host can still receive a delayed leave after returning active:true.
// Require explicit confirmation before releasing any local pause.
fn confirm_resume(db: &mut Connection, link: &Link, through: i64) -> Result<()> {
    let reply = link
        .post(&json!({"op":"resume","through":through}))
        .context("delivery remains paused; check the connection and host version")?;
    ensure!(
        reply["resumed_through"]
            .as_i64()
            .is_some_and(|n| n >= through),
        "host did not confirm resumption; delivery remains paused"
    );
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure!(link.current(&tx)?, "connection changed");
    tx.execute(
        "UPDATE links SET disconnecting=0 WHERE room=? AND departure_seq=? AND disconnecting",
        params![link.name, through],
    )?;
    tx.commit()?;
    Ok(())
}

// Only an explicit sync can settle a reservation or cancel a departure.
fn transfer(name: &str, resolve: bool, stopping: impl Fn() -> bool) -> Result<Value> {
    ensure!(!stopping(), "sync stopped");
    let mut db = store::open()?;
    // Capture both the local pause IDs and the last issued sequence from
    // one snapshot. A later departure must survive this sync on both sides.
    let snapshot = db.transaction()?;
    let link = Link::load(&snapshot, name)?;
    let bindings = {
        let mut q = snapshot.prepare(
            "SELECT m.id,b.handle,b.joining,d.id FROM members m JOIN bindings b ON m.id=b.member
             LEFT JOIN departures d ON d.member=m.id
             WHERE m.active AND m.room=? AND (? OR (NOT b.joining AND d.id IS NULL)) ORDER BY m.id",
        )?;
        q.query_map(params![name, resolve], |r| {
            Ok(Binding {
                member: r.get(0)?,
                handle: r.get(1)?,
                joining: r.get(2)?,
                departure: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let through: Option<i64> = if resolve {
        snapshot
            .query_row(
                "SELECT departure_seq FROM links WHERE room=? AND (disconnecting OR ?)",
                params![name, bindings.iter().any(|b| b.departure.is_some())],
                |r| r.get(0),
            )
            .optional()?
    } else {
        None
    };
    snapshot.commit()?;
    ack::recover(&mut db, &link.name)?;
    if !bindings.is_empty() {
        store::expire_attempts(&db)?;
    }
    if let Some(seq) = through {
        confirm_resume(&mut db, &link, seq)?;
    } else if bindings.is_empty() && !stopping() {
        // An explicit sync should validate the grant even before the first join.
        link.post(&json!({"op":"sync","entries":[]}))?;
    }
    let mut count = 0;
    for batch in bindings.chunks(BATCH) {
        ensure!(!stopping(), "sync stopped");
        let entries = batch
            .iter()
            .map(|b| b.entry(&db))
            .collect::<Result<Vec<_>>>()?;
        let response = link.post(&json!({"op":"sync","entries":entries}))?;
        ensure!(!stopping(), "sync stopped");
        let items = response["entries"]
            .as_array()
            .filter(|a| a.len() == batch.len())
            .context("invalid sync response")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(link.current(&tx)?, "connection changed");
        for ((item, binding), request) in items.iter().zip(batch).zip(entries) {
            let Binding {
                member,
                handle,
                joining,
                departure,
            } = binding;
            ensure!(item["handle"] == *handle, "mismatched session handle");
            // A slow response must not release a pause from a newer leave.
            if !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM members WHERE id=?1 AND active
                    AND (SELECT id FROM departures WHERE member=?1) IS ?2)",
                params![member, departure],
                |r| r.get::<_, bool>(0),
            )? {
                continue;
            }
            if !item["active"]
                .as_bool()
                .context("missing membership status")?
            {
                store::deactivate(&tx, *member)?;
                continue;
            }
            if *joining {
                tx.execute("UPDATE bindings SET joining=0 WHERE member=?", [member])?;
            }
            if let Some(id) = departure {
                tx.execute("DELETE FROM departures WHERE id=?", [id])?;
            }
            if request["prior"].is_string() {
                reconcile(&tx, *member, item)?;
            }
            if let Some(reply) = item.get("ack") {
                let id = message::id(&request["holding"])?;
                ack::confirm(&tx, *member, id, ack::receipt_time(id, reply)?)?;
            }
            if let Some(id) = request["receipt"]["id"].as_str() {
                tx.execute(
                    "UPDATE inbound SET reported=1 WHERE member=?1 AND local_id=(
                        SELECT id FROM messages WHERE recipient=?1 AND uuid=?2)",
                    params![member, id],
                )?;
            }
            if !item["message"].is_null() {
                count += import(&tx, *member, &item["message"])?;
            }
        }
        ensure!(!stopping(), "sync stopped");
        tx.commit()?;
    }
    Ok(json!({"synced":name,"imported":count}))
}

// Compare offers and report results only after restoring original host UUIDs.
pub(super) fn restore_ids(db: &Connection, link: &Link, member: Option<i64>) -> Result<()> {
    let legacy: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM inbound i JOIN members m ON i.member=m.id
         WHERE m.active AND m.room=?1 AND (?2 IS NULL OR m.id=?2)
           AND i.legacy_id IS NOT NULL AND NOT i.reported)",
        params![link.name, member],
        |r| r.get(0),
    )?;
    if legacy {
        transfer(&link.name, false, || false)?;
    }
    Ok(())
}

// Freeze new claims and collect the last result in one local transaction.
// No lock is held during the HTTP request. A prompt already in flight might
// have been accepted, so a departure cannot attest that it was cancelled.
pub(super) fn prepare_departure(
    db: &mut Connection,
    link: &Link,
    member: Option<i64>,
    request: &mut Value,
) -> Result<()> {
    restore_ids(db, link, member)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure!(link.current(&tx)?, "connection changed");
    let seq: i64 = tx
        .query_row(
            "UPDATE links SET departure_seq=departure_seq+1,disconnecting=?2
             WHERE room=?1 AND (NOT disconnecting OR ?2) RETURNING departure_seq",
            params![link.name, member.is_none()],
            |r| r.get(0),
        )
        .optional()?
        .context("disconnect unconfirmed; retry disconnect or sync first")?;
    let paused = tx.execute(
        "INSERT OR REPLACE INTO departures(member)
         SELECT m.id FROM members m JOIN bindings b ON b.member=m.id
         WHERE m.active AND m.room=?1 AND (?2 IS NULL OR m.id=?2)",
        params![link.name, member],
    )?;
    ensure!(
        member.is_none() || paused == 1,
        "membership changed before leave"
    );
    // Invalidate preflight attempts before taking the receipt snapshot. A
    // successful resume can then reclaim them without reviving old workers.
    tx.execute(
        "UPDATE messages SET state='pending',preparation=NULL,due=0
         WHERE preparation IS NOT NULL AND recipient IN (
             SELECT member FROM departures d JOIN members m ON d.member=m.id
             WHERE m.room=?1 AND (?2 IS NULL OR m.id=?2)
         )",
        params![link.name, member],
    )?;
    let results = store::list(
        &tx,
        "SELECT json_object('handle',b.handle,'id',msg.uuid,'state',
            CASE msg.state WHEN 'pending' THEN 'cancelled' WHEN 'sending' THEN 'unknown' ELSE msg.state END)
         FROM members m JOIN bindings b ON m.id=b.member JOIN inbound i ON i.member=m.id
         JOIN messages msg ON msg.id=i.local_id
         WHERE m.active AND m.room=?1 AND (?2 IS NULL OR m.id=?2) AND NOT i.reported",
        params![link.name, member],
    )?;
    tx.commit()?;
    request["departure"] = json!(seq);
    request["receipts"] = results;
    Ok(())
}

// The host serializes recovery with leave/disconnect in the grant transaction.
// A single high-water mark covers retries and never regresses on late replies.
pub(super) fn resume(db: &Connection, grant: &Grant, req: &Value) -> Result<Value> {
    let through = req["through"]
        .as_i64()
        .filter(|n| *n >= 0)
        .context("invalid departure sequence")?;
    let confirmed: i64 = db.query_row(
        "UPDATE grants SET resumed_through=max(resumed_through,?1)
         WHERE id=?2 RETURNING resumed_through",
        [through, grant.id],
        |r| r.get(0),
    )?;
    Ok(json!({"resumed_through":confirmed}))
}

// The host commits these receipts and the membership change together.
pub(super) fn record_departure(
    db: &Connection,
    grant: &Grant,
    handle: Option<&str>,
    req: &Value,
) -> Result<()> {
    let seq = match req.get("departure") {
        None => 0, // Old v2 clients did not number their departures.
        Some(n) => n
            .as_i64()
            .filter(|n| *n > 0)
            .context("invalid departure sequence")?,
    };
    ensure!(
        db.query_row(
            "SELECT resumed_through < ? FROM grants WHERE id=?",
            [seq, grant.id],
            |r| r.get::<_, bool>(0)
        )?,
        "departure cancelled by sync"
    );
    let Some(receipts) = req.get("receipts") else {
        return Ok(());
    };
    for receipt in receipts.as_array().context("invalid departure receipts")? {
        let key = receipt["handle"]
            .as_str()
            .filter(|key| valid_key(key) && handle.is_none_or(|h| h == *key))
            .context("invalid receipt handle")?;
        if let Some(member) = store::membership(db, &grant.address(key))? {
            record(db, member, receipt, true)?;
        }
    }
    Ok(())
}

fn reconcile(db: &Connection, member: i64, item: &Value) -> Result<()> {
    let msg = &item["message"];
    if item["resume"] == true {
        let id = message::id(&msg["id"])?;
        let parent = message::optional(&msg["reply_to"])?;
        db.execute(
            "UPDATE messages SET uuid=?,reply_to=? WHERE id IN (
                 SELECT local_id FROM inbound WHERE member=? AND legacy_id IS NOT NULL)",
            params![id.to_string(), parent.map(|p| p.to_string()), member],
        )?;
        db.execute(
            "UPDATE inbound SET legacy_id=NULL WHERE member=? AND legacy_id IS NOT NULL",
            [member],
        )?;
    } else {
        // A receipt reached the host before the upgrade but its response was lost.
        ensure!(
            msg.is_null() || item["resume"] == false,
            "missing upgrade confirmation"
        );
        db.execute(
            "UPDATE inbound SET reported=1 WHERE member=? AND legacy_id IS NOT NULL",
            [member],
        )?;
    }
    Ok(())
}
