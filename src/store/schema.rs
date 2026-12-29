//! Bootstrap and upgrade under the same write lock, once per database.
use anyhow::{Result, ensure};
use rusqlite::{Connection, TransactionBehavior};
use std::time::Duration;
use uuid::Uuid;

const CURRENT: i64 = 6;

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
        let shared = tx.table_exists(None, "grants")?;
        if previous < 3 && shared {
            tx.execute_batch(
                "ALTER TABLE grants ADD COLUMN resumed_through INTEGER NOT NULL DEFAULT -1;
                 ALTER TABLE links ADD COLUMN departure_seq INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE links ADD COLUMN disconnecting INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        // Identify pre-sharing databases before the schema 5 grant rebuild
        // temporarily renames the old table.
        if previous == 0 && !shared && tx.table_exists(None, "messages")? {
            migrate_manual_adapter(&tx)?;
        }
        if previous < 5 {
            prepare_observation(&tx, shared)?;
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
        // Schema 6 only adds the optional sharing settings in schema.sql.
        // Do not rebuild grants or regenerate an existing timeline.
        if previous < 5 {
            if shared {
                restore_grants(&tx)?;
            }
            tx.execute_batch(include_str!("observation.sql"))?;
        }
        tx.pragma_update(None, "user_version", CURRENT)?;
    }
    tx.commit()?;
    Ok(())
}

fn version(db: &Connection) -> Result<i64> {
    let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    ensure!(
        matches!(version, 0 | 2..=CURRENT),
        "unsupported database version {version}"
    );
    Ok(version)
}

// SQLite needs a table rebuild to extend the grant kind constraint. Keep
// its dependent table with the old parent until both copies are complete.
fn prepare_observation(db: &Connection, shared: bool) -> Result<()> {
    if db.table_exists(None, "members")? {
        db.execute_batch(
            "ALTER TABLE members ADD COLUMN public_id TEXT;
             ALTER TABLE members ADD COLUMN member_kind TEXT NOT NULL DEFAULT 'agent'
                 CHECK(member_kind IN ('agent','human'));",
        )?;
    }
    if shared {
        if db.table_exists(None, "cancelled_joins")? {
            db.execute_batch("ALTER TABLE cancelled_joins RENAME TO old_cancelled_joins;")?;
        }
        db.execute_batch(
            "DROP INDEX IF EXISTS room_grants;
             ALTER TABLE grants RENAME TO old_grants;",
        )?;
    }
    Ok(())
}

fn restore_grants(db: &Connection) -> Result<()> {
    db.execute_batch(
        "INSERT INTO grants(id,room,kind,digest,resumed_through,created)
         SELECT id,room,kind,digest,resumed_through,created FROM old_grants;
         -- Deleted grants still reserve their addresses, even if none survived.
         DELETE FROM sqlite_sequence WHERE name='grants';
         INSERT INTO sqlite_sequence(name,seq)
         SELECT 'grants',seq FROM sqlite_sequence WHERE name='old_grants';",
    )?;
    if db.table_exists(None, "old_cancelled_joins")? {
        db.execute_batch(
            "INSERT INTO cancelled_joins SELECT grant_id,handle FROM old_cancelled_joins;
             DROP TABLE old_cancelled_joins;",
        )?;
    }
    db.execute_batch("DROP TABLE old_grants;")?;
    Ok(())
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

    fn pre_observer_database() -> Result<Connection> {
        let mut db = original_database()?;
        initialize(&mut db)?;
        db.execute_batch(
            "DROP TRIGGER forget_changes;
             DROP VIEW activity_items;
             DROP VIEW live_observers;
             DROP VIEW observed_rooms;
             DROP VIEW host_members;
             DROP TRIGGER watch_delivery;
             DROP TRIGGER watch_ack;
             DROP TRIGGER timeline_dm;
             DROP TABLE observer_changes;
             DROP TABLE observer_connections;
             DROP TABLE room_activity;
             DROP INDEX member_public_id;
             ALTER TABLE members DROP COLUMN public_id;
             ALTER TABLE members DROP COLUMN member_kind;
             DROP TABLE cancelled_joins;
             DROP TABLE grants;
             CREATE TABLE grants(
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                room TEXT NOT NULL REFERENCES rooms ON DELETE CASCADE,
                kind TEXT NOT NULL CHECK(kind IN ('invite','machine','manual')),
                digest BLOB NOT NULL UNIQUE,
                resumed_through INTEGER NOT NULL DEFAULT -1,
                created INTEGER NOT NULL DEFAULT(unixepoch())
             );
             CREATE TABLE cancelled_joins(
                grant_id INTEGER NOT NULL REFERENCES grants ON DELETE CASCADE,
                handle TEXT NOT NULL, PRIMARY KEY(grant_id,handle)
             );
             PRAGMA user_version=4;",
        )?;
        Ok(db)
    }

    #[test]
    fn schema_five_keeps_grants_and_timeline_private_by_default() -> Result<()> {
        let mut db = original_database()?;
        initialize(&mut db)?;
        db.execute_batch(
            "DROP TABLE sharing_settings;
             INSERT INTO grants(room,kind,label,digest) VALUES('r','observer','audit',zeroblob(32));
             INSERT INTO observer_changes(room,event) VALUES('r','start');
             PRAGMA user_version=5;",
        )?;
        let snapshot = crate::store::observation::snapshot(&db, "r")?;
        initialize(&mut db)?;
        assert_eq!(version(&db)?, CURRENT);
        assert_eq!(crate::store::observation::snapshot(&db, "r")?, snapshot);
        assert_eq!(
            db.query_row("SELECT label FROM grants", [], |r| r.get::<_, String>(0))?,
            "audit"
        );
        let count: i64 = db.query_row("SELECT count(*) FROM sharing_settings", [], |r| r.get(0))?;
        assert_eq!(count, 0);
        Ok(())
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
    fn unversioned_shared_inbox_remains_manual_during_grant_rebuild() -> Result<()> {
        let mut db = original_database()?;
        db.execute_batch(
            "CREATE TABLE grants(id INTEGER PRIMARY KEY AUTOINCREMENT,room TEXT,kind TEXT,
                                 digest BLOB,created INTEGER);
             CREATE TABLE links(room TEXT PRIMARY KEY,endpoint TEXT,credential TEXT);
             INSERT INTO grants VALUES(2,'r','manual',x'0102',123);
             UPDATE members SET harness='manual', session='manual:a' WHERE id=1;",
        )?;
        initialize(&mut db)?;
        assert_eq!(crate::store::membership(&db, "manual:a")?, Some(1));
        assert!(
            db.prepare("SELECT 1 FROM grants WHERE id=2 AND kind='manual' AND resumed_through=-1")?
                .exists([])?
        );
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
    fn v4_keeps_grants_receipts_and_one_event_per_change() -> Result<()> {
        let mut db = pre_observer_database()?;
        db.execute_batch(
            "INSERT INTO grants(id,room,kind,digest,resumed_through,created)
                VALUES(4,'r','machine',x'0102',7,123),(9,'r','manual',x'03',-1,456);
             INSERT INTO cancelled_joins VALUES(4,'retired');
             DELETE FROM grants WHERE id=9;
             INSERT INTO acknowledgements(recipient,uuid,acknowledged_at)
                SELECT recipient,uuid,321 FROM messages WHERE id=9;
             INSERT INTO members(room,alias,session,harness)
                VALUES('r','new','@4:another','@agy');
             INSERT INTO messages(uuid,sender,recipient,author,target,kind,body,state,created)
                VALUES(uuid_v4(),3,1,'old','a','member.renamed','new','quiet',322),
                      (uuid_v4(),3,2,'old','b','member.renamed','new','quiet',322),
                      (uuid_v4(),3,1,'new','a','dm','secret','pending',322),
                      (uuid_v4(),3,1,'new','a','dm','secret','pending',322);
             UPDATE members SET active=0 WHERE id=3;",
        )?;
        initialize(&mut db)?;
        assert!(
            db.prepare(
                "SELECT 1 FROM grants JOIN cancelled_joins ON grant_id=id
             WHERE id=4 AND room='r' AND kind='machine' AND digest=x'0102'
               AND resumed_through=7 AND created=123 AND handle='retired'",
            )?
            .exists([])?
        );
        db.execute(
            "INSERT INTO grants(room,kind,digest) VALUES('r','observer',x'04')",
            [],
        )?;
        assert_eq!(db.last_insert_rowid(), 10);
        let history = crate::store::observation::history(&db, "r", Page::default())?;
        let items = history["items"].as_array().unwrap();
        assert_eq!(items.len(), 5);
        assert_eq!(items[0]["acknowledged_at"], 321);
        assert_eq!(items[1]["reply_to"], items[0]["id"]);
        assert_eq!(items[2]["kind"], "member.renamed");
        assert_eq!(items[2]["previous_alias"], "old");
        assert_eq!(items[2]["alias"], "new");
        assert_eq!(items[2]["member_id"], items[3]["from_id"]);
        assert!(items[3]["from_id"].is_string());
        assert_ne!(items[3]["id"], items[4]["id"]);
        initialize(&mut db)?;
        assert_eq!(
            history,
            crate::store::observation::history(&db, "r", Page::default())?
        );
        db.execute("DELETE FROM grants WHERE id=4", [])?;
        assert_eq!(
            db.query_row("SELECT count(*) FROM cancelled_joins", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
        Ok(())
    }

    #[test]
    fn v3_upgrade_keeps_preparations_and_does_not_infer_ack_from_submission() -> Result<()> {
        let mut db = pre_observer_database()?;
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
        let mut db = pre_observer_database()?;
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
