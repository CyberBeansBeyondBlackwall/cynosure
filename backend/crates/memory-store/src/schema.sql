-- Authoritative rows (including indexes over the ledger).
CREATE TABLE IF NOT EXISTS memory_setup (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    config TEXT NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS memory_source (
    rowid INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE,
    body TEXT NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS memory_event (
    seq INTEGER PRIMARY KEY,
    source TEXT NOT NULL REFERENCES memory_source(id),
    at TEXT NOT NULL,
    change TEXT NOT NULL,
    request TEXT,
    changes TEXT NOT NULL DEFAULT '[]',
    undo_of INTEGER UNIQUE REFERENCES memory_event(seq),
    run TEXT,
    activation TEXT,
    UNIQUE (run, activation),
    CHECK ((run IS NULL) = (activation IS NULL)),
    CHECK ((run IS NULL) = (request IS NULL))
) STRICT;
CREATE INDEX IF NOT EXISTS memory_event_source ON memory_event(source, seq);

CREATE TABLE IF NOT EXISTS memory_event_entity (
    entity TEXT NOT NULL,
    seq INTEGER NOT NULL REFERENCES memory_event(seq),
    PRIMARY KEY (entity, seq)
) STRICT, WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS memory_merge (
    seq INTEGER PRIMARY KEY REFERENCES memory_event(seq),
    from_id TEXT NOT NULL,
    into_id TEXT NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS memory_merge_from ON memory_merge(from_id, into_id);
CREATE INDEX IF NOT EXISTS memory_merge_into ON memory_merge(into_id, from_id);
CREATE TABLE IF NOT EXISTS memory_protected_identity (
    entity TEXT PRIMARY KEY,
    first_event INTEGER NOT NULL REFERENCES memory_event(seq)
) STRICT, WITHOUT ROWID;

-- Rebuildable view. Keep stable raw link targets; resolve via aliases at read time.
CREATE TABLE IF NOT EXISTS memory_entity (
    id TEXT PRIMARY KEY,
    canonical TEXT NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS memory_entity_canonical ON memory_entity(canonical, id);
CREATE TABLE IF NOT EXISTS memory_slot (
    rowid INTEGER PRIMARY KEY,
    entity TEXT NOT NULL,
    name TEXT NOT NULL,
    type_id TEXT NOT NULL,
    data TEXT NOT NULL,
    seq INTEGER NOT NULL REFERENCES memory_event(seq),
    body TEXT NOT NULL,
    UNIQUE (entity, name)
) STRICT;
CREATE INDEX IF NOT EXISTS memory_slot_type ON memory_slot(type_id, entity, name);
CREATE INDEX IF NOT EXISTS memory_slot_type_name ON memory_slot(type_id, name, entity);
CREATE INDEX IF NOT EXISTS memory_slot_name ON memory_slot(name, entity);
CREATE TABLE IF NOT EXISTS memory_link (
    component INTEGER NOT NULL REFERENCES memory_slot(rowid) ON DELETE CASCADE,
    field TEXT NOT NULL,
    target TEXT NOT NULL,
    PRIMARY KEY (component, field, target)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS memory_link_target ON memory_link(target, component, field);
CREATE VIRTUAL TABLE IF NOT EXISTS memory_source_fts USING fts5(body);
CREATE VIRTUAL TABLE IF NOT EXISTS memory_slot_fts USING fts5(body);
CREATE TRIGGER IF NOT EXISTS memory_source_insert AFTER INSERT ON memory_source BEGIN
    INSERT INTO memory_source_fts(rowid, body) VALUES (new.rowid, new.body);
END;
CREATE TRIGGER IF NOT EXISTS memory_slot_insert AFTER INSERT ON memory_slot BEGIN
    INSERT INTO memory_slot_fts(rowid, body) VALUES (new.rowid, new.body);
END;
CREATE TRIGGER IF NOT EXISTS memory_slot_delete AFTER DELETE ON memory_slot BEGIN
    DELETE FROM memory_slot_fts WHERE rowid = old.rowid;
END;

-- Trusted identity allocation, not entity materialization or a projection.
CREATE TABLE IF NOT EXISTS memory_reservation (
    namespace TEXT NOT NULL,
    key TEXT NOT NULL,
    entity TEXT NOT NULL UNIQUE,
    PRIMARY KEY (namespace, key)
) STRICT, WITHOUT ROWID;
