CREATE TABLE IF NOT EXISTS scheduler_schedules (
    id TEXT PRIMARY KEY,
    expression TEXT NOT NULL,
    event TEXT NOT NULL,
    time_zone TEXT NOT NULL,
    next_ms INTEGER NOT NULL,
    last_ms INTEGER
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS scheduler_retired_event (event TEXT PRIMARY KEY) STRICT;

CREATE INDEX IF NOT EXISTS scheduler_due ON scheduler_schedules (next_ms, id);
