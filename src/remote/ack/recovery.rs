//! A committed host operation and its local bookkeeping have independent
//! outcomes. Never replay the HTTP operation to retry a local write.
use super::{confirm, undo_attempt};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use std::path::{Path, PathBuf};
use uuid::Uuid;

fn journal(db: &Connection) -> Result<PathBuf> {
    // rusqlite returns None for a non-UTF-8 database path on Unix.
    let dir = match db.path() {
        Some(path) => Path::new(path)
            .parent()
            .context("missing client database path")?
            .to_owned(),
        None => crate::platform::state_path()?,
    };
    ensure!(dir.is_absolute(), "missing client database path");
    Ok(dir.join("ack-recovery.sqlite"))
}

// A null time here means a definite rejection of ONE attempt. Never
// record a timeout or other ambiguous outcome in this journal.
fn apply(tx: &Transaction<'_>, member: i64, id: Uuid, at: Option<i64>) -> Result<()> {
    match at {
        Some(time) => confirm(tx, member, id, time),
        None => undo_attempt(tx, member, id),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::remote) enum Settlement {
    Applied,
    Deferred,
}

pub(in crate::remote) fn settle(
    db: &mut Connection,
    member: i64,
    handle: &str,
    id: Uuid,
    at: Option<i64>,
) -> Result<Settlement> {
    let write = (|| -> Result<()> {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        apply(&tx, member, id, at)?;
        tx.commit()?;
        Ok(())
    })();
    if let Err(error) = write {
        let pending = Connection::open(journal(db)?)?;
        pending.execute_batch(
            "CREATE TABLE IF NOT EXISTS outcomes(handle TEXT NOT NULL, uuid TEXT NOT NULL, at INTEGER);",
        )?;
        pending
            .execute(
                "INSERT INTO outcomes VALUES(?,?,?)",
                params![handle, id.to_string(), at],
            )
            .with_context(|| format!("could not save local ACK outcome after {error}"))?;
        return Ok(Settlement::Deferred);
    }
    Ok(Settlement::Applied)
}

pub(in crate::remote) fn recover(db: &mut Connection, room: &str) -> Result<()> {
    let path = journal(db)?;
    if !path.try_exists()? {
        return Ok(());
    }
    // SQLite commits both files together. A restart or concurrent sync
    // cannot decrement the same attempt twice. A new membership always
    // has a different handle, even when a room or session name is reused.
    db.execute(
        "ATTACH DATABASE ? AS recovery",
        [path.as_os_str().as_encoded_bytes()],
    )?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if tx.table_exists(Some("recovery"), "outcomes")? {
        {
            let mut query = tx.prepare(
                "SELECT b.member,o.uuid,o.at FROM recovery.outcomes o
                 JOIN bindings b ON o.handle=b.handle JOIN members m ON m.id=b.member
                 WHERE m.room=? AND m.active",
            )?;
            let mut rows = query.query([room])?;
            while let Some(row) = rows.next()? {
                let uuid = row.get::<_, String>(1)?;
                apply(&tx, row.get(0)?, Uuid::parse_str(&uuid)?, row.get(2)?)?;
            }
        }
        // Retire orphaned records too, but never settle another link's holds.
        tx.execute(
            "DELETE FROM recovery.outcomes WHERE handle NOT IN (
                 SELECT b.handle FROM bindings b JOIN members m ON m.id=b.member
                 WHERE m.active AND m.room<>?
             )",
            [room],
        )?;
    }
    tx.commit()?;
    db.execute_batch("DETACH DATABASE recovery;")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn local_lock_defers_each_known_outcome_once_across_restarts() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("state.sqlite");
        let mut db = Connection::open(&path)?;
        crate::store::initialize(&mut db)?;
        db.busy_timeout(Duration::ZERO)?;
        db.execute_batch(
            "INSERT INTO rooms VALUES('room');
             INSERT INTO members(room,alias,session,harness) VALUES('room','test','agy:a','agy');
             INSERT INTO bindings(member,handle,requested,joining) VALUES(1,'handle','test',0);",
        )?;
        let accepted = Uuid::new_v4();
        let refused = Uuid::new_v4();
        for id in [accepted, refused] {
            // Each has a concurrent attempt whose response was lost.
            db.execute(
                "INSERT INTO acknowledgements(recipient,uuid,attempts) VALUES(1,?,2)",
                [id.to_string()],
            )?;
        }
        let lock = Connection::open(&path)?;
        lock.execute_batch("BEGIN EXCLUSIVE")?;
        assert_eq!(
            settle(&mut db, 1, "handle", accepted, Some(123))?,
            Settlement::Deferred
        );
        assert_eq!(
            settle(&mut db, 1, "handle", refused, None)?,
            Settlement::Deferred
        );
        drop(db);
        lock.execute_batch("ROLLBACK")?;
        for room in ["other", "room", "room"] {
            let mut db = Connection::open(&path)?;
            crate::store::initialize(&mut db)?;
            recover(&mut db, room)?;
            let state = |id: Uuid| {
                db.query_row(
                "SELECT attempts,acknowledged_at FROM acknowledgements WHERE recipient=1 AND uuid=?",
                [id.to_string()],
                |r| Ok((r.get::<_,i64>(0)?, r.get::<_,Option<i64>>(1)?)),
            )
            };
            if room == "other" {
                assert_eq!(state(accepted)?, (2, None));
                assert_eq!(state(refused)?, (2, None));
            } else {
                assert_eq!(state(accepted)?, (0, Some(123)));
                assert_eq!(state(refused)?, (1, None));
            }
        }
        Ok(())
    }
}
