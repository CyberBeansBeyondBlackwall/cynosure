CREATE TABLE IF NOT EXISTS messages (
    plugin TEXT NOT NULL,
    direction TEXT NOT NULL CHECK (direction IN ('inbound', 'outbound')),
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    payload TEXT NOT NULL,
    PRIMARY KEY (plugin, direction, sequence)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS cursors (
    reader TEXT NOT NULL,
    plugin TEXT NOT NULL,
    direction TEXT NOT NULL CHECK (direction IN ('inbound', 'outbound')),
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    PRIMARY KEY (reader, plugin, direction)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS checkpoints (
    run TEXT PRIMARY KEY,
    revision INTEGER NOT NULL CHECK (revision > 0),
    state TEXT NOT NULL
) STRICT, WITHOUT ROWID;
