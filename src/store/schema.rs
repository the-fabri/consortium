//! Bootstrap and upgrade under the same write lock, once per database.
use anyhow::{Result, ensure};
use rusqlite::{Connection, TransactionBehavior};
use std::time::Duration;
use uuid::Uuid;

const CURRENT: i64 = 4;

pub(crate) fn initialize(db: &mut Connection) -> Result<()> {
    db.busy_timeout(Duration::from_secs(3))?;
    db.pragma_update(None, "foreign_keys", true)?;
    // SQLite calls this once per row of a membership event's INSERT SELECT.
    db.create_scalar_function(
        "uuid_v4",
        0,
        rusqlite::functions::FunctionFlags::SQLITE_UTF8,
        |_| Ok(Uuid::new_v4().to_string()),
    )?;
    if version(db)? == CURRENT {
        return Ok(());
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let previous = version(&tx)?;
    if previous != CURRENT {
        // Sharing tables can also exist in the unversioned preview.
        if previous < 3 && tx.table_exists(None, "grants")? {
            tx.execute_batch(
                "ALTER TABLE grants ADD COLUMN resumed_through INTEGER NOT NULL DEFAULT -1;
                 ALTER TABLE links ADD COLUMN departure_seq INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE links ADD COLUMN disconnecting INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        if previous == 0 {
            migrate(&tx)?;
        } else {
            if previous == 2 {
                // Existing sending rows may already have reached their harness.
                tx.execute_batch("ALTER TABLE messages ADD COLUMN preparation TEXT;")?;
            }
            // Schema 4 adds an empty ACK table and a read view. No previous
            // delivery state is evidence of a participant's acknowledgement.
            tx.execute_batch(include_str!("../schema.sql"))?;
        }
        tx.pragma_update(None, "user_version", CURRENT)?;
    }
    tx.commit()?;
    Ok(())
}

fn version(db: &Connection) -> Result<i64> {
    let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    ensure!(
        matches!(version, 0 | 2 | 3 | CURRENT),
        "unsupported database version {version}"
    );
    Ok(version)
}

// v0.2.0 only: manual was a valid adapter name before shared/manual
// inboxes existed. Move that namespace once, including its session IDs.
// Keep this compatibility step entirely inside the unversioned upgrade.
fn migrate_manual_adapter(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    let used = |name: &str| {
        tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM members WHERE harness=?)",
            [name],
            |r| r.get::<_, bool>(0),
        )
    };
    if used("manual")? {
        let mut name = "legacy-manual".to_owned();
        let mut n = 2;
        while used(&name)? {
            name = format!("legacy-manual-{n}");
            n += 1;
        }
        tx.execute(
            "UPDATE members SET harness=?1, session=?1||substr(session,length('manual')+1)
             WHERE harness='manual'",
            [&name],
        )?;
    }
    Ok(())
}

// Both the original local DB and the pre-release sharing DB were unversioned.
// Rebuild only the queue tables, preserving row numbers and delivery state.
fn migrate(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    let old = tx.table_exists(None, "messages")?;
    let imports = tx.table_exists(None, "inbound")?;
    if old {
        if !tx.table_exists(None, "grants")? {
            migrate_manual_adapter(tx)?;
        }
        tx.execute_batch(
            "DROP VIEW IF EXISTS entries;
             DROP INDEX IF EXISTS inbox;
             DROP INDEX IF EXISTS ready;
             ALTER TABLE messages RENAME TO messages_v1;",
        )?;
    }
    if imports {
        tx.execute_batch(
            "DROP INDEX IF EXISTS outstanding;
             ALTER TABLE inbound RENAME TO inbound_v1;",
        )?;
    }
    tx.execute_batch(include_str!("../schema.sql"))?;
    if old {
        tx.execute_batch(
            "INSERT INTO messages(id,uuid,sender,recipient,author,target,kind,body,state,due,created)
             SELECT id,uuid_v4(),sender,recipient,author,target,kind,body,state,due,created FROM messages_v1;
             UPDATE messages AS m SET reply_to=p.uuid FROM messages_v1 AS old JOIN messages AS p ON p.id=old.parent
             WHERE m.id=old.id AND m.sender<>m.recipient;"
        )?;
    }
    if imports {
        // v1 offered only the first pending item per remote membership, but
        // did not record whether a client downloaded it. A forced retirement
        // before the first v2 poll cannot safely call that item cancelled.
        tx.execute_batch(
            "UPDATE messages SET offered=1 WHERE id IN (
                 SELECT min(msg.id) FROM messages msg JOIN members m ON m.id=msg.recipient
                 WHERE m.active AND m.harness GLOB '@*' AND m.harness<>'@manual'
                   AND msg.state='pending'
                 GROUP BY msg.recipient
             );",
        )?;
        // Imported copies use sender=recipient. Their old parent, like host_id,
        // belonged to a different database. Sync restores the host's UUIDs.
        tx.execute_batch(
            "INSERT INTO inbound(local_id,member,reported,legacy_id)
             SELECT local_id,member,reported,CASE WHEN NOT reported THEN host_id END FROM inbound_v1;
             DROP TABLE inbound_v1;
             UPDATE links SET endpoint=substr(endpoint,1,length(endpoint)-8)||'/v2/link'
             WHERE substr(endpoint,-8)='/v1/link';"
        )?;
    }
    if old {
        tx.execute_batch("DROP TABLE messages_v1;")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, actions::execute, message::Page, store::claim};

    fn original_database() -> Result<Connection> {
        let db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE rooms(name TEXT PRIMARY KEY);
            INSERT INTO rooms VALUES('r');
            CREATE TABLE members(id INTEGER PRIMARY KEY AUTOINCREMENT,room TEXT,alias TEXT,session TEXT,harness TEXT,active INTEGER DEFAULT 1);
            INSERT INTO members(room,alias,session,harness) VALUES('r','a','codex:a','codex'),('r','b','agy:b','agy');
            CREATE TABLE messages(id INTEGER PRIMARY KEY AUTOINCREMENT,sender INTEGER,recipient INTEGER,author TEXT,target TEXT,kind TEXT,body TEXT,parent INTEGER,state TEXT,due INTEGER,created INTEGER);
            CREATE VIEW entries AS SELECT * FROM messages;
            INSERT INTO messages VALUES(9,1,2,'a','b','dm','old',NULL,'submitted',0,123),
                                       (17,2,1,'b','a','dm','answer',9,'pending',0,124);")?;
        Ok(db)
    }

    #[test]
    fn retiring_a_v1_remote_before_sync_only_marks_the_old_queue_head_uncertain() -> Result<()> {
        let mut db = original_database()?;
        db.execute_batch(
            "CREATE TABLE inbound(local_id INTEGER,member INTEGER,reported INTEGER,host_id INTEGER);
             UPDATE members SET harness='@agy', session='@1:remote' WHERE id=1;
             INSERT INTO messages VALUES(18,2,1,'b','a','dm','later',NULL,'pending',0,125);",
        )?;
        initialize(&mut db)?;
        crate::store::deactivate(&db, 1)?;
        let mut q = db.prepare("SELECT state FROM messages WHERE recipient=1 ORDER BY id")?;
        let states = q
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(states, ["unknown", "cancelled"]);
        Ok(())
    }

    #[test]
    fn pre_sharing_manual_adapter_moves_once_without_taking_over_another_harness() -> Result<()> {
        let mut db = original_database()?;
        db.execute_batch(
            "UPDATE members SET session='manual:a', harness='manual' WHERE id=1;
             INSERT INTO members(room,alias,session,harness)
             VALUES('r','third','legacy-manual:a','legacy-manual');",
        )?;
        initialize(&mut db)?;
        let renamed = "legacy-manual-2";
        assert_eq!(crate::store::membership(&db, "legacy-manual-2:a")?, Some(1));
        assert_eq!(crate::store::membership(&db, "legacy-manual:a")?, Some(3));
        assert_eq!(crate::store::membership(&db, "manual:a")?, None);
        assert_eq!(claim(&mut db, renamed, None)?.unwrap().row_id, 17);
        let result = execute(
            &mut db,
            Some("agy:b"),
            Command::Send {
                alias: "a".into(),
                body: "more".into(),
            },
        )?;
        assert_eq!(result["state"], "pending");
        crate::store::insert_member(&db, "manual:a", "manual", "r", "fourth")?;
        initialize(&mut db)?;
        assert_eq!(crate::store::membership(&db, "manual:a")?, Some(4));
        Ok(())
    }

    #[test]
    fn failed_backfill_rolls_back_schema_data_and_version() -> Result<()> {
        let mut db = original_database()?;
        // Simulate a broken foreign key that fails after renaming the tables.
        db.execute("UPDATE messages SET recipient=999 WHERE id=17", [])?;
        assert!(initialize(&mut db).is_err());
        assert_eq!(version(&db)?, 0);
        assert!(!db.table_exists(None, "messages_v1")?);
        assert_eq!(
            db.query_row("SELECT parent FROM entries WHERE id=17", [], |r| r
                .get::<_, i64>(0))?,
            9
        );
        db.execute("UPDATE messages SET recipient=1 WHERE id=17", [])?;
        initialize(&mut db)?;
        assert_eq!(version(&db)?, CURRENT);
        Ok(())
    }

    #[test]
    fn v3_upgrade_keeps_preparations_and_does_not_infer_ack_from_submission() -> Result<()> {
        let mut db = original_database()?;
        initialize(&mut db)?;
        let job = crate::store::prepare(&mut db, "codex", None)?.unwrap();
        db.execute_batch(
            "DROP VIEW correspondence;
             DROP TABLE acknowledgements;
             PRAGMA user_version=3;",
        )?;
        initialize(&mut db)?;
        let rows = execute(
            &mut db,
            Some("agy:b"),
            Command::History {
                alias: "a".into(),
                page: Page::default(),
            },
        )?;
        assert_eq!(rows[0]["state"], "submitted");
        assert_eq!(
            rows[0].get("acknowledged_at"),
            Some(&serde_json::Value::Null)
        );
        assert_eq!(rows[1]["reply_to"], rows[0]["id"]);
        assert_eq!(rows[1]["state"], "sending");
        assert_eq!(
            job.start(&db)?.unwrap().id,
            crate::message::id(&rows[1]["id"])?
        );
        Ok(())
    }

    #[test]
    fn v2_upgrade_preserves_pauses_and_does_not_replay_in_flight_messages() -> Result<()> {
        let mut db = original_database()?;
        initialize(&mut db)?;
        db.execute_batch(
            "DROP VIEW correspondence;
             DROP TABLE acknowledgements;
             ALTER TABLE messages DROP COLUMN preparation;
             ALTER TABLE grants DROP COLUMN resumed_through;
             ALTER TABLE links DROP COLUMN departure_seq;
             ALTER TABLE links DROP COLUMN disconnecting;
             PRAGMA user_version=2;
             UPDATE messages SET state='sending' WHERE id=17;
             INSERT INTO grants(room,kind,digest) VALUES('r','machine',x'01');
             INSERT INTO rooms VALUES('remote');
             INSERT INTO links VALUES('remote','http://localhost/v2/link','key');
             INSERT INTO members(room,alias,session,harness) VALUES('remote','c','agy:c','agy');
             INSERT INTO bindings(member,handle,requested,joining) VALUES(3,'handle','c',0);
             INSERT INTO departures(member) VALUES(3);",
        )?;
        let id = |db: &Connection| {
            db.query_row("SELECT uuid FROM messages WHERE id=17", [], |r| {
                r.get::<_, String>(0)
            })
        };
        let before = id(&db)?;
        initialize(&mut db)?;
        assert_eq!(version(&db)?, CURRENT);
        assert_eq!(id(&db)?, before);
        assert!(claim(&mut db, "codex", None)?.is_none());
        let state: String =
            db.query_row("SELECT state FROM messages WHERE id=17", [], |r| r.get(0))?;
        assert_eq!(state, "unknown");
        assert!(crate::store::membership(&db, "agy:c")?.is_none());
        let defaults: (i64, i64, bool) = db.query_row(
            "SELECT resumed_through,departure_seq,disconnecting FROM grants,links",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        assert_eq!(defaults, (-1, 0, false));
        Ok(())
    }

    #[test]
    fn migration_keeps_reply_chains_and_pending_delivery_stable_across_reopens() -> Result<()> {
        let mut db = original_database()?;
        initialize(&mut db)?;
        let history = |db: &mut Connection| {
            execute(
                db,
                Some("agy:b"),
                Command::History {
                    alias: "a".into(),
                    page: Page::default(),
                },
            )
        };
        let prior = history(&mut db)?;
        let id = crate::message::id(&prior[0]["id"])?;
        assert_eq!(prior[0]["body"], "old");
        assert_eq!(prior[0]["state"], "submitted");
        assert_eq!(prior[1]["reply_to"], prior[0]["id"]);
        assert_eq!(prior[1]["created"], 124);
        initialize(&mut db)?;
        assert_eq!(history(&mut db)?, prior);
        let job = claim(&mut db, "codex", None)?.unwrap();
        assert_eq!(job.row_id, 17);
        assert_eq!(job.id, crate::message::id(&prior[1]["id"])?);
        assert!(job.text.contains(&id.to_string()));
        execute(
            &mut db,
            Some("agy:b"),
            Command::Reply {
                id,
                body: "more".into(),
            },
        )?;
        assert_eq!(history(&mut db)?[2]["reply_to"], prior[0]["id"]);
        Ok(())
    }
}
