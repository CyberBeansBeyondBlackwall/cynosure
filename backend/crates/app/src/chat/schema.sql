CREATE TABLE IF NOT EXISTS chat_event (
    seq INTEGER PRIMARY KEY,
    id TEXT NOT NULL,
    position INTEGER NOT NULL,
    message TEXT NOT NULL,
    notification TEXT,
    pending INTEGER NOT NULL,
    pending_total INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS chat_event_id ON chat_event(id,seq DESC);
CREATE UNIQUE INDEX IF NOT EXISTS chat_creation ON chat_event(id) WHERE position=seq;
CREATE VIEW IF NOT EXISTS chat_current AS
    SELECT e.* FROM chat_event e WHERE e.seq=(SELECT MAX(seq) FROM chat_event WHERE id=e.id);
CREATE TABLE IF NOT EXISTS chat_publication (source TEXT PRIMARY KEY, message TEXT NOT NULL UNIQUE);
CREATE TABLE IF NOT EXISTS chat_binding (page TEXT PRIMARY KEY, message TEXT NOT NULL, source TEXT NOT NULL UNIQUE, reversal INTEGER);
CREATE TABLE IF NOT EXISTS chat_seen_authority (source TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS chat_reply_cursor (singleton INTEGER PRIMARY KEY CHECK (singleton=1), position INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS chat_reply_comment (singleton INTEGER PRIMARY KEY CHECK (singleton=1), message TEXT NOT NULL);
