//! A client owns its notification attempts. The host owns the DM and ACK
//! time. Freeze just this UUID while the two sides exchange their decisions.
use super::{client::Link, sync};
use crate::{message, store};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::Value;
use uuid::Uuid;

pub(super) fn prepare(db: &mut Connection, link: &Link, member: i64, id: Uuid) -> Result<String> {
    sync::restore_ids(db, link, Some(member))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure!(link.current(&tx)?, "connection changed");
    let key = params![member, id.to_string()];
    tx.execute(
        "UPDATE messages SET state='pending',preparation=NULL,due=0
         WHERE recipient=?1 AND uuid=?2 AND kind='dm' AND preparation IS NOT NULL",
        key,
    )?;
    let state: Option<String> = tx
        .query_row(
            "SELECT state FROM messages WHERE recipient=?1 AND uuid=?2 AND kind='dm'",
            key,
            |r| r.get(0),
        )
        .optional()?;
    // An offer may arrive after this snapshot. The same key gates imports
    // and claims. Retain the first observation even across a lost response.
    let started: bool = tx.query_row(
        "INSERT INTO acknowledgements(recipient,uuid,attempts,sending_at_request)
         VALUES(?1,?2,1,?3)
         ON CONFLICT(recipient,uuid) DO UPDATE SET attempts=attempts+(acknowledged_at IS NULL)
         RETURNING sending_at_request",
        params![member, id.to_string(), state.as_deref() == Some("sending")],
        |r| r.get(0),
    )?;
    tx.commit()?;
    Ok(match state.as_deref() {
        Some(s @ ("submitted" | "unknown" | "sending" | "rejected")) => s.to_owned(),
        Some("pending") if started => "rejected".into(),
        _ => "skipped".into(),
    })
}

// Only a definite rejection of every attempt can release an unconfirmed
// pause. A successful concurrent ACK always wins.
pub(super) fn undo_attempt(tx: &Transaction<'_>, member: i64, id: Uuid) -> Result<()> {
    let key = params![member, id.to_string()];
    tx.execute(
        "UPDATE acknowledgements SET attempts=attempts-1
         WHERE recipient=? AND uuid=? AND acknowledged_at IS NULL",
        key,
    )?;
    tx.execute(
        "DELETE FROM acknowledgements WHERE recipient=? AND uuid=?
         AND acknowledged_at IS NULL AND attempts=0",
        key,
    )?;
    Ok(())
}

pub(super) fn confirm(tx: &Transaction<'_>, member: i64, id: Uuid, reply: &Value) -> Result<()> {
    ensure!(message::id(&reply["id"])? == id, "mismatched ACK");
    let at = reply["acknowledged_at"]
        .as_i64()
        .context("missing ACK time")?;
    let started = tx
        .query_row(
            "UPDATE acknowledgements SET acknowledged_at=?,attempts=0
             WHERE recipient=? AND uuid=? AND acknowledged_at IS NULL
             RETURNING sending_at_request",
            params![at, member, id.to_string()],
            |r| r.get::<_, bool>(0),
        )
        .optional()?;
    let Some(started) = started else {
        // A duplicate response must not alter delivery a second time.
        return Ok(());
    };
    if started {
        // A definite refusal during the HTTP request has already returned
        // this job to pending. Report it instead of scheduling another try.
        tx.execute(
            "UPDATE messages SET state='rejected'
             WHERE recipient=? AND uuid=? AND state='pending'",
            params![member, id.to_string()],
        )?;
    } else {
        store::skip_unsent(tx, member, id)?;
        // The host recorded this terminal snapshot together with the ACK.
        tx.execute(
            "UPDATE inbound SET reported=1 WHERE member=?1 AND local_id=(
                SELECT id FROM messages WHERE recipient=?1 AND uuid=?2)",
            params![member, id.to_string()],
        )?;
    }
    Ok(())
}

// On the host an offered job still looks pending until the client reports
// its result. An in-flight send will report via normal sync.
pub(super) fn record(db: &Connection, member: i64, id: Uuid, notification: &Value) -> Result<()> {
    let state = notification
        .as_str()
        .context("missing notification snapshot")?;
    if state == "sending" {
        return Ok(());
    }
    ensure!(
        matches!(state, "skipped" | "submitted" | "unknown" | "rejected"),
        "invalid notification result"
    );
    db.execute(
        "UPDATE messages SET state=? WHERE recipient=? AND uuid=? AND offered AND state='pending'",
        params![state, member, id.to_string()],
    )?;
    Ok(())
}

// Sync can recover a lost reply for a held job, but cannot create an ACK.
pub(super) fn timestamp(db: &Connection, member: i64, id: Uuid) -> Result<Option<i64>> {
    Ok(db
        .query_row(
            "SELECT acknowledged_at FROM acknowledgements
             WHERE recipient=? AND uuid=? AND acknowledged_at IS NOT NULL",
            params![member, id.to_string()],
            |r| r.get(0),
        )
        .optional()?)
}
