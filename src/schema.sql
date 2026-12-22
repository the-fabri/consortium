PRAGMA foreign_keys=ON;
CREATE TABLE IF NOT EXISTS rooms(name TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS members(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    room TEXT NOT NULL REFERENCES rooms ON DELETE CASCADE,
    alias TEXT NOT NULL, session TEXT NOT NULL, harness TEXT NOT NULL,
    active INTEGER NOT NULL DEFAULT 1
);
CREATE UNIQUE INDEX IF NOT EXISTS session_room ON members(session) WHERE active=1;
CREATE UNIQUE INDEX IF NOT EXISTS room_alias ON members(room,alias) WHERE active=1;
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
    sender INTEGER NOT NULL REFERENCES members ON DELETE CASCADE,
    recipient INTEGER NOT NULL REFERENCES members ON DELETE CASCADE,
    author TEXT NOT NULL, target TEXT NOT NULL, kind TEXT NOT NULL, body TEXT NOT NULL,
    parent INTEGER, state TEXT NOT NULL, due INTEGER NOT NULL DEFAULT 0,
    created INTEGER NOT NULL DEFAULT(unixepoch())
);
CREATE INDEX IF NOT EXISTS inbox ON messages(recipient,state,id);
CREATE INDEX IF NOT EXISTS ready ON messages(state,due);
CREATE VIEW IF NOT EXISTS entries AS
SELECT id,sender,recipient,kind,state,due,
    json_object('id',id,'from',author,'to',target,'kind',kind,'body',body,
                'reply_to',parent,'state',state,'created',created) AS payload
FROM messages;

-- The host stores only credential digests. A grant belongs to exactly one
-- room. Remote session addresses use @<grant>:<handle>, outside the local
-- session grammar. Never reuse a grant number after revocation.
CREATE TABLE IF NOT EXISTS grants(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    room TEXT NOT NULL REFERENCES rooms ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK(kind IN ('invite','machine','manual')),
    digest BLOB NOT NULL UNIQUE,
    created INTEGER NOT NULL DEFAULT(unixepoch())
);
CREATE INDEX IF NOT EXISTS room_grants ON grants(room);

-- On a connecting machine, reserve a name in the same namespace as local
-- rooms. The host owns the roster, inbox and message IDs. Local memberships
-- let existing harness workers keep their locks, pause state and watch tokens.
CREATE TABLE IF NOT EXISTS links(
    room TEXT PRIMARY KEY REFERENCES rooms ON DELETE CASCADE,
    endpoint TEXT NOT NULL,
    credential TEXT NOT NULL UNIQUE
);
CREATE TABLE IF NOT EXISTS bindings(
    member INTEGER PRIMARY KEY REFERENCES members ON DELETE CASCADE,
    handle TEXT NOT NULL UNIQUE,
    requested TEXT NOT NULL,
    joining INTEGER NOT NULL DEFAULT 1
);
-- A host may offer the same pending message until it receives a receipt.
-- Keep the uniqueness check durable across restarts and lost responses.
CREATE TABLE IF NOT EXISTS inbound(
    local_id INTEGER PRIMARY KEY REFERENCES messages ON DELETE CASCADE,
    member INTEGER NOT NULL REFERENCES members ON DELETE CASCADE,
    host_id INTEGER NOT NULL,
    reported INTEGER NOT NULL DEFAULT 0,
    UNIQUE(member,host_id)
);
CREATE INDEX IF NOT EXISTS outstanding ON inbound(member,local_id) WHERE NOT reported;
