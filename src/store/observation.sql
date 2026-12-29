-- Schema 5. Keep the host's timeline independent of per-recipient wakeups.
-- Numeric row IDs, grant handles and native session addresses stay private.
UPDATE members SET public_id=uuid_v4()
 WHERE public_id IS NULL AND NOT EXISTS(SELECT 1 FROM links WHERE room=members.room);

CREATE VIEW host_members AS
SELECT id,public_id,room,alias,active,member_kind AS kind,
       CASE WHEN member_kind='human' THEN 'human' ELSE ltrim(harness,'@') END AS harness,
       CASE WHEN harness IN ('manual','@manual') THEN 'manual' ELSE 'automatic' END AS delivery
FROM members WHERE public_id IS NOT NULL;

-- One row per logical event. DM text, delivery and receipts stay in their
-- original tables. Imported copies on a loopback link have sender=recipient.
CREATE TABLE room_activity(
    seq INTEGER PRIMARY KEY,
    room TEXT NOT NULL REFERENCES rooms ON DELETE CASCADE,
    uuid TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL,
    member INTEGER NOT NULL REFERENCES members ON DELETE CASCADE,
    alias TEXT, previous_alias TEXT,
    message INTEGER UNIQUE REFERENCES messages ON DELETE CASCADE,
    created INTEGER NOT NULL DEFAULT(unixepoch())
);
CREATE INDEX room_timeline ON room_activity(room,seq);
CREATE INDEX activity_member ON room_activity(member);

-- A single INSERT SELECT produced adjacent copies of each legacy membership
-- event. Use the first copy as its public record. There is no evidence of
-- historical events without recipients or past intermediate delivery states.
-- Do not materialize a window over DM bodies during an upgrade.
INSERT INTO room_activity(room,uuid,kind,member,alias,previous_alias,message,created)
SELECT s.room,m.uuid,m.kind,m.sender,CASE WHEN m.kind<>'dm' THEN m.body END,
       CASE WHEN m.kind='member.renamed' THEN m.author END,
       CASE WHEN m.kind='dm' THEN m.id END,m.created
FROM messages m JOIN host_members s ON s.id=m.sender
WHERE m.sender<>m.recipient AND (m.kind='dm' OR NOT EXISTS (
    SELECT 1 FROM messages p WHERE p.id=(SELECT max(id) FROM messages WHERE id<m.id)
    AND (p.sender,p.kind,p.author,p.body)=(m.sender,m.kind,m.author,m.body)
))
ORDER BY m.id;

CREATE TRIGGER timeline_dm AFTER INSERT ON messages
WHEN NEW.kind='dm' AND NEW.sender<>NEW.recipient
BEGIN
    INSERT INTO room_activity(room,uuid,kind,member,message,created)
    SELECT room,NEW.uuid,'dm',NEW.sender,NEW.id,NEW.created FROM host_members WHERE id=NEW.sender;
END;

-- A LEFT JOIN on the compound correspondence view can materialize every
-- DM in every room for a single event. Look up only the selected DM by ID.
CREATE VIEW activity_items AS
SELECT a.seq,a.uuid,a.room,
       CASE WHEN a.kind='dm' THEN
           (SELECT json_set(c.payload,'$.from_id',s.public_id,'$.to_id',r.public_id)
            FROM correspondence c JOIN host_members r ON r.id=c.recipient
            WHERE c.id=a.message AND c.sender=a.member AND r.room=a.room)
       ELSE
           json_object('kind',a.kind,'id',a.uuid,'created',a.created,'member_id',s.public_id,
                       'alias',a.alias,'previous_alias',a.previous_alias,'harness',s.harness,
                       'member_kind',s.kind,'delivery',s.delivery)
       END AS payload
FROM room_activity a JOIN host_members s ON s.id=a.member AND s.room=a.room;

-- Presence is a short-lived property of a stream. Revoke cascades through
-- this table; a killed server cannot leave permanent observers behind.
CREATE TABLE observer_connections(
    uuid TEXT PRIMARY KEY,
    grant_id INTEGER NOT NULL REFERENCES grants ON DELETE CASCADE,
    connected_at INTEGER NOT NULL DEFAULT(unixepoch()),
    expires INTEGER NOT NULL
);
CREATE INDEX observer_grant ON observer_connections(grant_id);
CREATE VIEW live_observers AS
SELECT g.room,g.id AS grant_id,g.label,o.uuid,o.connected_at
FROM observer_connections o JOIN grants g ON g.id=o.grant_id
WHERE o.expires>unixepoch() AND g.kind IN ('observer','observer+human');

-- A bounded replay window only for shared rooms. Write from the same
-- transactions as CLI, worker and link changes, across independent processes.
-- Each change has its own opaque resume cursor, even for the same DM.
CREATE TABLE observer_changes(
    seq INTEGER PRIMARY KEY,
    room TEXT NOT NULL REFERENCES rooms ON DELETE CASCADE,
    cursor TEXT NOT NULL UNIQUE DEFAULT(lower(hex(randomblob(16)))),
    event TEXT NOT NULL,
    item INTEGER REFERENCES room_activity ON DELETE CASCADE,
    state TEXT, previous_state TEXT,
    at INTEGER NOT NULL DEFAULT(unixepoch())
);
CREATE INDEX room_changes ON observer_changes(room,seq);
CREATE INDEX change_item ON observer_changes(item);
CREATE VIEW observed_rooms AS
SELECT name FROM rooms WHERE EXISTS(
    SELECT 1 FROM grants WHERE room=name AND kind IN ('observer','observer+human')
);

CREATE TRIGGER trim_changes AFTER INSERT ON observer_changes
BEGIN
    DELETE FROM observer_changes WHERE room=NEW.room AND seq<=(
        SELECT seq FROM observer_changes WHERE room=NEW.room ORDER BY seq DESC LIMIT 1 OFFSET 1024
    );
END;
CREATE TRIGGER forget_changes AFTER DELETE ON grants
WHEN OLD.kind IN ('observer','observer+human') AND NOT EXISTS(
    SELECT 1 FROM observed_rooms WHERE name=OLD.room
)
BEGIN
    DELETE FROM observer_changes WHERE room=OLD.room;
END;
CREATE TRIGGER watch_activity AFTER INSERT ON room_activity
WHEN EXISTS(SELECT 1 FROM observed_rooms WHERE name=NEW.room)
BEGIN
    INSERT INTO observer_changes(room,event,item,state)
    VALUES(NEW.room,CASE WHEN NEW.kind='dm' THEN 'message.created' ELSE NEW.kind END,NEW.seq,
           (SELECT state FROM messages WHERE id=NEW.message));
END;
CREATE TRIGGER watch_delivery AFTER UPDATE OF state ON messages
WHEN NEW.kind='dm' AND OLD.state<>NEW.state AND NEW.sender<>NEW.recipient
BEGIN
    INSERT INTO observer_changes(room,event,item,state,previous_state)
    SELECT room,'message.delivery_changed',seq,NEW.state,OLD.state FROM room_activity
    WHERE message=NEW.id AND EXISTS(SELECT 1 FROM observed_rooms WHERE name=room);
END;
-- Host ACKs are first inserted with a time. NULL holds and confirmations
-- on connecting machines must never produce a second, client-side event.
CREATE TRIGGER watch_ack AFTER INSERT ON acknowledgements
WHEN NEW.acknowledged_at IS NOT NULL
BEGIN
    INSERT INTO observer_changes(room,event,item,at)
    SELECT a.room,'message.acknowledged',a.seq,NEW.acknowledged_at
    FROM room_activity a JOIN messages m ON m.id=a.message
    WHERE a.uuid=NEW.uuid AND m.recipient=NEW.recipient
      AND EXISTS(SELECT 1 FROM observed_rooms WHERE name=a.room);
END;
