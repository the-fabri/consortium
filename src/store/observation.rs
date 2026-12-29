//! Read only the host's logical timeline. None of these paths open an
//! inbox, take work from a queue or infer presence from a membership.
use super::{list, rows};
use crate::message::{PAGE_SIZE, Page};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use uuid::Uuid;

pub fn count(db: &Connection, room: &str) -> Result<i64> {
    Ok(db.query_row(
        "SELECT count(*) FROM live_observers WHERE room=?",
        [room],
        |r| r.get(0),
    )?)
}

pub fn roster(db: &Connection, room: &str, details: bool) -> Result<Value> {
    let members = list(
        db,
        "SELECT json_object('alias',alias,'harness',harness) FROM host_members
         WHERE active AND room=? ORDER BY alias",
        [room],
    )?;
    with_observers(db, room, members, details)
}

// A participant must be able to address a particular membership without
// granting access to the room's messages, queue depths or observation feed.
pub fn recipients(db: &Connection, room: &str, details: bool) -> Result<Value> {
    let members = list(
        db,
        "SELECT json_object('id',public_id,'alias',alias,'kind',kind,'harness',harness)
         FROM host_members WHERE active AND room=? ORDER BY alias",
        [room],
    )?;
    with_observers(db, room, members, details)
}

fn with_observers(db: &Connection, room: &str, members: Value, details: bool) -> Result<Value> {
    let mut result = json!({"members":members,"observer_count":count(db, room)?});
    if details {
        result["observers"] = list(
            db,
            "SELECT json_object('label',coalesce(label,'Viewer'),'connected_at',connected_at)
             FROM live_observers WHERE room=? ORDER BY connected_at,uuid",
            [room],
        )?;
    }
    Ok(result)
}

fn last_item(db: &Connection, room: &str) -> Result<Option<(i64, String)>> {
    Ok(db
        .query_row(
            "SELECT seq,uuid FROM room_activity WHERE room=? ORDER BY seq DESC LIMIT 1",
            [room],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

pub fn snapshot(db: &Connection, room: &str) -> Result<Value> {
    let members = list(db,
        "SELECT json_object('id',public_id,'alias',alias,'harness',harness,'kind',kind,'delivery',delivery,
            'pending_dms',(SELECT count(*) FROM messages WHERE recipient=m.id AND kind='dm' AND state='pending'),
            'sending_dms',(SELECT count(*) FROM messages WHERE recipient=m.id AND kind='dm' AND state='sending'))
         FROM host_members m WHERE active AND room=? ORDER BY alias", [room])?;
    let cursor: String = db.query_row(
        "SELECT cursor FROM observer_changes WHERE room=? ORDER BY seq DESC LIMIT 1",
        [room],
        |r| r.get(0),
    )?;
    Ok(
        json!({"name":room,"members":members,"observer_count":count(db,room)?,
        "cursor":cursor,"through":last_item(db,room)?.map(|(_,id)|id)}),
    )
}

pub fn history(db: &Connection, room: &str, page: Page) -> Result<Value> {
    let position = |id: Uuid| -> Result<i64> {
        db.query_row(
            "SELECT seq FROM room_activity WHERE room=? AND uuid=?",
            params![room, id.to_string()],
            |r| r.get(0),
        )
        .optional()?
        .context("cursor outside this consortium's history")
    };
    let after = page.after.map(position).transpose()?.unwrap_or_default();
    let end = if let Some(last) = page.through {
        Some((position(last)?, last.to_string()))
    } else {
        last_item(db, room)?
    };
    let (end, through) = end.unzip();
    ensure!(after <= end.unwrap_or_default(), "after is beyond through");
    let order = if page.latest { "DESC" } else { "ASC" };
    let items = rows(
        db,
        &format!(
            "SELECT payload FROM activity_items WHERE room=? AND seq>? AND seq<=?
                  ORDER BY seq {order} LIMIT ?"
        ),
        params![room, after, end, page.limit.unwrap_or(PAGE_SIZE) + 1],
        |_| {},
    )?;
    Ok(page.finish(items, through))
}

pub fn position(db: &Connection, room: &str, cursor: &str) -> Result<Option<i64>> {
    Ok(db
        .query_row(
            "SELECT seq FROM observer_changes WHERE room=? AND cursor=?",
            [room, cursor],
            |r| r.get(0),
        )
        .optional()?)
}

pub struct Change {
    pub cursor: String,
    pub event: String,
    pub data: Value,
}

/// Emit the state at the time of each change, even if the latest receipt
/// is already visible to a history request running alongside the stream.
pub fn next(db: &Connection, room: &str, after: i64) -> Result<Option<Change>> {
    let mut q = db.prepare_cached(
        "SELECT c.cursor,c.event,c.item,c.state,c.at,a.uuid,c.previous_state,r.public_id
         FROM observer_changes c JOIN room_activity a ON a.seq=c.item AND a.room=c.room
         LEFT JOIN messages m ON m.id=a.message
         LEFT JOIN members r ON r.id=m.recipient AND r.room=c.room
         WHERE c.room=? AND c.seq>? ORDER BY c.seq LIMIT 1",
    )?;
    let mut result = q.query(params![room, after])?;
    let Some(row) = result.next()? else {
        return Ok(None);
    };
    let event: String = row.get(1)?;
    let data = match event.as_str() {
        // History can already show a newer delivery state, or this DM may
        // be on a page the viewer has yet to load. Make the delta complete.
        "message.delivery_changed" => json!({
            "id":row.get::<_,String>(5)?,
            "to_id":row.get::<_,String>(7)?,
            "previous_state":row.get::<_,String>(6)?,
            "state":row.get::<_,String>(3)?
        }),
        "message.acknowledged" => {
            json!({"id":row.get::<_,String>(5)?,"acknowledged_at":row.get::<_,i64>(4)?})
        }
        _ => {
            let payload: String = db.query_row(
                "SELECT payload FROM activity_items WHERE room=? AND seq=?",
                params![room, row.get::<_, i64>(2)?],
                |r| r.get(0),
            )?;
            let mut item: Value = serde_json::from_str(&payload)?;
            if event == "message.created" {
                item["state"] = row.get::<_, String>(3)?.into();
                item["acknowledged_at"] = Value::Null;
            }
            item
        }
    };
    Ok(Some(Change {
        cursor: row.get(0)?,
        event,
        data,
    }))
}
