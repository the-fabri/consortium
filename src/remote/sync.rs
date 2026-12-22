//! The host keeps the head of each inbox pending until a terminal receipt.
//! A client imports each (membership, host ID) once. Losing either HTTP
//! response can repeat an offer or receipt, never the local delivery.
use super::{client::Link, host::Grant, valid_key};
use crate::store;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};

const BATCH: usize = 16;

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
            result.push(json!({"handle":handle,"active":false}));
            continue;
        };
        if !item["receipt"].is_null() {
            let receipt = &item["receipt"];
            let id = receipt["id"].as_i64().context("invalid receipt ID")?;
            let state = receipt["state"]
                .as_str()
                .filter(|s| matches!(*s, "unknown" | "submitted"))
                .context("invalid receipt state")?;
            db.execute(
                "UPDATE messages SET state=? WHERE recipient=? AND id=? AND state='pending'",
                params![state, member, id],
            )?;
        }
        // Don't download the same body on every poll while the harness
        // is offline. Test the ID after selecting the head to preserve FIFO.
        let head: Option<String> = db
            .query_row(
                "SELECT payload FROM entries WHERE id=(
                SELECT id FROM messages WHERE recipient=?1 AND state='pending' ORDER BY id LIMIT 1
             ) AND id IS NOT ?2",
                params![member, item["holding"].as_i64()],
                |r| r.get(0),
            )
            .optional()?;
        let message = head
            .map(|s| serde_json::from_str::<Value>(&s))
            .transpose()?;
        result.push(json!({"handle":handle,"active":true,"message":message}));
    }
    Ok(json!({"entries":result}))
}

pub fn links(db: &Connection) -> Result<Vec<String>> {
    let mut q = db.prepare(
        "SELECT DISTINCT l.room FROM links l JOIN members m ON l.room=m.room
         JOIN bindings b ON b.member=m.id WHERE m.active AND NOT b.joining AND m.harness<>'manual'",
    )?;
    Ok(q.query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn import(db: &Connection, member: i64, msg: &Value) -> Result<usize> {
    let id = msg["id"]
        .as_i64()
        .filter(|i| *i > 0)
        .context("invalid message ID")?;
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
    // Local rows are private worker jobs. The sender lives only on the host.
    let n = db.execute(
        "INSERT INTO messages(sender,recipient,author,target,kind,body,parent,state,created)
       SELECT ?1,?1,?2,?3,?4,?5,?6,'pending',?7
       WHERE NOT EXISTS(SELECT 1 FROM inbound WHERE member=?1 AND host_id=?8)",
        params![
            member,
            author,
            target,
            kind,
            body,
            msg["reply_to"].as_i64(),
            created,
            id
        ],
    )?;
    if n == 1 {
        db.execute(
            "INSERT INTO inbound(local_id,member,host_id) VALUES(?,?,?)",
            params![db.last_insert_rowid(), member, id],
        )?;
    }
    Ok(n)
}

pub fn sync(name: &str) -> Result<Value> {
    let mut db = store::open()?;
    let link = Link::load(&db, name)?;
    let bindings = {
        let mut q = db.prepare(
            "SELECT m.id,b.handle FROM members m JOIN bindings b ON m.id=b.member
                WHERE m.active AND m.room=? AND NOT b.joining ORDER BY m.id",
        )?;
        q.query_map([name], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };
    if bindings.is_empty() {
        // An explicit sync should validate the grant even before the first join.
        link.post(&json!({"op":"sync","entries":[]}))?;
    }
    let mut count = 0;
    for batch in bindings.chunks(BATCH) {
        let mut entries = Vec::new();
        for (member, handle) in batch {
            let outstanding = db
                .query_row(
                    "SELECT i.host_id,m.state FROM inbound i JOIN messages m ON i.local_id=m.id
                 WHERE i.member=? AND NOT i.reported ORDER BY i.local_id LIMIT 1",
                    [member],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?;
            let mut entry = json!({"handle":handle});
            if let Some((id, state)) = outstanding {
                if matches!(state.as_str(), "unknown" | "submitted") {
                    entry["receipt"] = json!({"id":id,"state":state});
                } else {
                    entry["holding"] = json!(id);
                }
            }
            entries.push(entry);
        }
        let response = link.post(&json!({"op":"sync","entries":entries}))?;
        let items = response["entries"]
            .as_array()
            .filter(|a| a.len() == batch.len())
            .context("invalid sync response")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(link.current(&tx)?, "connection changed");
        for ((item, (member, handle)), request) in items.iter().zip(batch).zip(entries) {
            ensure!(item["handle"] == *handle, "mismatched session handle");
            if !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM members WHERE id=? AND active)",
                [member],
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
            if let Some(id) = request["receipt"]["id"].as_i64() {
                tx.execute(
                    "UPDATE inbound SET reported=1 WHERE member=? AND host_id=?",
                    params![member, id],
                )?;
            }
            if !item["message"].is_null() {
                count += import(&tx, *member, &item["message"])?;
            }
        }
        tx.commit()?;
    }
    Ok(json!({"synced":name,"imported":count}))
}
