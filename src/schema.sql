PRAGMA foreign_keys=ON;
CREATE TABLE IF NOT EXISTS rooms(name TEXT PRIMARY KEY);
-- NULL is the host default. A room override belongs to this incarnation
-- of the consortium, even if its last grant is revoked.
CREATE TABLE IF NOT EXISTS sharing_settings(
    room TEXT UNIQUE REFERENCES rooms(name) ON DELETE CASCADE,
    share_version INTEGER NOT NULL CHECK(share_version IN (0,1))
);
-- SQLite UNIQUE treats NULLs as distinct. Allow just one default.
CREATE UNIQUE INDEX IF NOT EXISTS sharing_default ON sharing_settings(1) WHERE room IS NULL;
CREATE TABLE IF NOT EXISTS members(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    room TEXT NOT NULL REFERENCES rooms ON DELETE CASCADE,
    alias TEXT NOT NULL, session TEXT NOT NULL, harness TEXT NOT NULL,
    active INTEGER NOT NULL DEFAULT 1,
    -- Assigned by the host for one membership, including after it retires.
    -- A connecting machine's local delivery reservation needs no public ID.
    public_id TEXT,
    -- Participant type survives grant revocation. The delivery harness and
    -- opaque session address do not identify a person.
    member_kind TEXT NOT NULL DEFAULT 'agent' CHECK(member_kind IN ('agent','human'))
);
CREATE UNIQUE INDEX IF NOT EXISTS session_room ON members(session) WHERE active=1;
CREATE UNIQUE INDEX IF NOT EXISTS room_alias ON members(room,alias) WHERE active=1;
CREATE UNIQUE INDEX IF NOT EXISTS member_public_id ON members(public_id);
CREATE TABLE IF NOT EXISTS preferences(
    member INTEGER REFERENCES members ON DELETE CASCADE,
    event TEXT NOT NULL, PRIMARY KEY(member,event)
);
-- At most one recovery prompt per listener outage. An explicit pause also
-- suppresses reminders until a listener starts successfully.
CREATE TABLE IF NOT EXISTS agy_recovery(
    member INTEGER PRIMARY KEY REFERENCES members ON DELETE CASCADE,
    -- Count stop requests since the last successful start (zero means unpaused).
    paused INTEGER NOT NULL DEFAULT 0
);
-- A recovery command is valid for one attempt during this outage only.
-- Deleting the reminder on successful startup also invalidates the command.
CREATE TABLE IF NOT EXISTS agy_recovery_request(
    member INTEGER PRIMARY KEY REFERENCES agy_recovery(member) ON DELETE CASCADE,
    token TEXT NOT NULL, claimed INTEGER NOT NULL DEFAULT 0
);
-- Only the latest Claude Code hook for a membership may wake the session.
CREATE TABLE IF NOT EXISTS claude_watch(
    member INTEGER PRIMARY KEY REFERENCES members ON DELETE CASCADE,
    token TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS messages(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    uuid TEXT NOT NULL,
    sender INTEGER NOT NULL REFERENCES members ON DELETE CASCADE,
    recipient INTEGER NOT NULL REFERENCES members ON DELETE CASCADE,
    author TEXT NOT NULL, target TEXT NOT NULL, kind TEXT NOT NULL, body TEXT NOT NULL,
    reply_to TEXT, state TEXT NOT NULL, due INTEGER NOT NULL DEFAULT 0,
    -- A worker can still abandon this attempt without ever writing to the harness.
    preparation TEXT,
    offered INTEGER NOT NULL DEFAULT 0,
    created INTEGER NOT NULL DEFAULT(unixepoch())
);
-- A loopback client can cache the same UUID as its host in this DB.
CREATE UNIQUE INDEX IF NOT EXISTS hosted_uuid ON messages(uuid) WHERE sender<>recipient;
CREATE UNIQUE INDEX IF NOT EXISTS received_uuid ON messages(recipient,uuid);
CREATE INDEX IF NOT EXISTS inbox ON messages(recipient,state,id);
CREATE INDEX IF NOT EXISTS ready ON messages(state,due);
CREATE VIEW IF NOT EXISTS entries AS
SELECT id,uuid,sender,recipient,kind,state,due,
    json_object('id',uuid,'from',author,'to',target,'kind',kind,'body',body,
                'reply_to',reply_to,'state',state,'created',created) AS payload
FROM messages;

-- A remote inbox can be read and acknowledged before the worker has even
-- imported the DM. Key the local suppression by membership and host UUID.
-- Only the host assigns the timestamp. A client may have unconfirmed calls.
CREATE TABLE IF NOT EXISTS acknowledgements(
    recipient INTEGER NOT NULL REFERENCES members ON DELETE CASCADE,
    uuid TEXT NOT NULL,
    acknowledged_at INTEGER,
    attempts INTEGER NOT NULL DEFAULT 0,
    -- A refusal while the ACK response is outstanding must survive retries.
    sending_at_request INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(recipient,uuid)
) WITHOUT ROWID;
-- Keep receipt metadata out of prompts, sync offers and membership events.
CREATE VIEW IF NOT EXISTS correspondence AS
SELECT e.id,e.uuid,e.sender,e.recipient,e.kind,
    CASE WHEN e.kind='dm' THEN json_set(e.payload,'$.acknowledged_at',a.acknowledged_at)
         ELSE e.payload END AS payload
FROM entries e LEFT JOIN acknowledgements a USING(recipient,uuid);

-- The host stores only credential digests. A grant belongs to exactly one
-- room. Remote session addresses use @<grant>:<handle>, outside the local
-- session grammar. Never reuse a grant number after revocation.
CREATE TABLE IF NOT EXISTS grants(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    room TEXT NOT NULL REFERENCES rooms ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK(kind IN ('invite','machine','manual','observer','human','observer+human')),
    label TEXT,
    digest BLOB NOT NULL UNIQUE,
    -- Sequence zero denotes a departure from a client predating numbered attempts.
    resumed_through INTEGER NOT NULL DEFAULT -1,
    created INTEGER NOT NULL DEFAULT(unixepoch())
);
CREATE INDEX IF NOT EXISTS room_grants ON grants(room);
-- A cancellation may reach the host before a delayed join. A handle closed
-- without a membership must stay closed until the grant is retired.
CREATE TABLE IF NOT EXISTS cancelled_joins(
    grant_id INTEGER NOT NULL REFERENCES grants ON DELETE CASCADE,
    handle TEXT NOT NULL,
    PRIMARY KEY(grant_id,handle)
);

-- On a connecting machine, reserve a name in the same namespace as local
-- rooms. The host owns the roster, inbox and message IDs. Local memberships
-- let existing harness workers keep their locks, pause state and watch tokens.
CREATE TABLE IF NOT EXISTS links(
    room TEXT PRIMARY KEY REFERENCES rooms ON DELETE CASCADE,
    endpoint TEXT NOT NULL,
    credential TEXT NOT NULL UNIQUE,
    departure_seq INTEGER NOT NULL DEFAULT 0,
    disconnecting INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS bindings(
    member INTEGER PRIMARY KEY REFERENCES members ON DELETE CASCADE,
    handle TEXT NOT NULL UNIQUE,
    requested TEXT NOT NULL,
    -- Zero once confirmed. Count attempts so a later rejection cannot
    -- release a reservation while a different response may have been lost.
    joining INTEGER NOT NULL DEFAULT 1
);
-- Quiesce workers before taking a final receipt snapshot. A failed departure
-- can be retried or resolved by an explicit sync without holding a DB lock.
CREATE TABLE IF NOT EXISTS departures(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    member INTEGER NOT NULL UNIQUE REFERENCES bindings(member) ON DELETE CASCADE
);
-- Exclude unconfirmed joins from harness hooks and live workers. Their
-- unique session reservation remains in members until the host resolves it.
CREATE VIEW IF NOT EXISTS participants AS
SELECT m.* FROM members m WHERE m.active
 AND NOT EXISTS(SELECT 1 FROM bindings b WHERE b.member=m.id AND b.joining)
 AND NOT EXISTS(SELECT 1 FROM departures d WHERE d.member=m.id);
-- A host may offer the same pending message until it receives a receipt.
-- Keep the uniqueness check durable across restarts and lost responses.
CREATE TABLE IF NOT EXISTS inbound(
    local_id INTEGER PRIMARY KEY REFERENCES messages ON DELETE CASCADE,
    member INTEGER NOT NULL REFERENCES members ON DELETE CASCADE,
    reported INTEGER NOT NULL DEFAULT 0,
    -- Unacknowledged v1 imports must be reconciled before workers use them.
    legacy_id INTEGER
);
CREATE INDEX IF NOT EXISTS outstanding ON inbound(member,local_id) WHERE NOT reported;
