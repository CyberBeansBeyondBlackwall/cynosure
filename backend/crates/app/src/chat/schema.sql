CREATE TABLE IF NOT EXISTS assistant_settings (
    singleton INTEGER PRIMARY KEY CHECK (singleton=1),
    name TEXT NOT NULL
);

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
-- Server-built Assistant Work evidence as shown at the time of the command.
CREATE TABLE IF NOT EXISTS chat_assistant_work (message TEXT PRIMARY KEY NOT NULL, report TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS chat_publication (source TEXT PRIMARY KEY, message TEXT NOT NULL UNIQUE);
CREATE TABLE IF NOT EXISTS chat_binding (page TEXT PRIMARY KEY, message TEXT NOT NULL, source TEXT NOT NULL UNIQUE, reversal INTEGER);
-- Each move leaves a page-specific address, effective at the new morning's creation.
CREATE TABLE IF NOT EXISTS chat_page_move (
    message TEXT NOT NULL,
    page TEXT NOT NULL,
    destination TEXT NOT NULL,
    position INTEGER NOT NULL,
    PRIMARY KEY(message, page)
);
CREATE TABLE IF NOT EXISTS chat_seen_authority (source TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS chat_reply_cursor (singleton INTEGER PRIMARY KEY CHECK (singleton=1), position INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS chat_reply_comment (singleton INTEGER PRIMARY KEY CHECK (singleton=1), message TEXT NOT NULL);

CREATE TABLE IF NOT EXISTS chat_automation_rule (
    case_id TEXT PRIMARY KEY,
    mode TEXT NOT NULL,
    revision INTEGER NOT NULL,
    changed_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS chat_automation_link (
    message TEXT NOT NULL,
    item INTEGER NOT NULL,
    case_id TEXT NOT NULL,
    PRIMARY KEY(message, item)
);
CREATE TABLE IF NOT EXISTS chat_automation_outbox (
    id TEXT PRIMARY KEY,
    pending TEXT NOT NULL
);

-- Separate in-process authority; a chat card payload is never an enable token.
CREATE TABLE IF NOT EXISTS authored_proposal (
    page TEXT PRIMARY KEY,
    message TEXT NOT NULL,
    actor TEXT NOT NULL,
    name TEXT NOT NULL,
    commit_id TEXT NOT NULL,
    document TEXT NOT NULL,
    baseline INTEGER
);
CREATE TABLE IF NOT EXISTS authored_activation (
    sequence INTEGER PRIMARY KEY,
    actor TEXT NOT NULL,
    at_ms INTEGER NOT NULL,
    name TEXT NOT NULL,
    commit_id TEXT NOT NULL,
    document TEXT NOT NULL,
    action TEXT NOT NULL CHECK (action IN ('enable', 'disable', 'restore')),
    page TEXT UNIQUE REFERENCES authored_proposal(page)
);
CREATE INDEX IF NOT EXISTS authored_activation_rule
    ON authored_activation(actor, name, sequence DESC);
CREATE TABLE IF NOT EXISTS authored_run_pin (
    run TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    commit_id TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS authored_event_route (
    activation INTEGER PRIMARY KEY REFERENCES authored_activation(sequence),
    plugin TEXT NOT NULL,
    event TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS authored_event_reservation (
    run TEXT PRIMARY KEY REFERENCES authored_run_pin(run),
    activation INTEGER NOT NULL REFERENCES authored_event_route(activation)
);

CREATE TABLE IF NOT EXISTS authored_schedule_start (
    run TEXT PRIMARY KEY REFERENCES authored_run_pin(run),
    activation INTEGER NOT NULL REFERENCES authored_activation(sequence),
    through_ms INTEGER NOT NULL,
    scheduled INTEGER NOT NULL CHECK (scheduled IN (0, 1))
);
CREATE INDEX IF NOT EXISTS authored_schedule_occurrence
    ON authored_schedule_start(activation, scheduled, through_ms);
CREATE TABLE IF NOT EXISTS authored_schedule_floor (
    activation INTEGER PRIMARY KEY REFERENCES authored_activation(sequence),
    through_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS authored_once_start (
    run TEXT PRIMARY KEY REFERENCES authored_schedule_start(run),
    fired_at_ms INTEGER NOT NULL
);

-- A successful authoring turn can publish only one card, even across restart.
CREATE TABLE IF NOT EXISTS chat_authored_turn (
    source TEXT PRIMARY KEY,
    page TEXT NOT NULL UNIQUE REFERENCES authored_proposal(page),
    previous TEXT REFERENCES chat_authored_turn(source)
);

CREATE TABLE IF NOT EXISTS chat_workflow_edit (
    message TEXT PRIMARY KEY,
    activation INTEGER NOT NULL REFERENCES authored_activation(sequence)
);

CREATE TABLE IF NOT EXISTS chat_profile_notice (
    message TEXT PRIMARY KEY,
    revision TEXT NOT NULL UNIQUE,
    section TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS chat_send_receipt (key TEXT PRIMARY KEY NOT NULL, message TEXT NOT NULL);

CREATE TABLE IF NOT EXISTS authored_activation_viewed (
    activation INTEGER PRIMARY KEY REFERENCES authored_activation(sequence)
);

CREATE TABLE IF NOT EXISTS mail_decision_scope (
    singleton INTEGER PRIMARY KEY CHECK (singleton=1),
    scope TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS mail_decision_repeat (
    letter_source TEXT PRIMARY KEY,
    authority TEXT NOT NULL,
    checkpoint_revision INTEGER NOT NULL,
    received_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS mail_decision_repeat_authority
    ON mail_decision_repeat(authority, received_at);
-- Who asked and since when, for the neutral «ждёт ответа с …» line.
CREATE TABLE IF NOT EXISTS mail_decision_wait (
    authority TEXT PRIMARY KEY,
    requester TEXT,
    since INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS mail_ingestion_recovery_v1 (
    source TEXT PRIMARY KEY, singleton INTEGER NOT NULL UNIQUE CHECK (singleton=1),
    sequence INTEGER NOT NULL CHECK (sequence>0), fingerprint TEXT NOT NULL,
    original_run TEXT NOT NULL UNIQUE, original_revision INTEGER NOT NULL,
    original_owner TEXT NOT NULL, run TEXT NOT NULL UNIQUE,
    settled INTEGER NOT NULL DEFAULT 0 CHECK (settled IN (0,1))
) STRICT;

CREATE TABLE IF NOT EXISTS web_action_receipt (
    id TEXT PRIMARY KEY,
    fingerprint TEXT NOT NULL,
    status INTEGER NOT NULL,
    content_type TEXT,
    body BLOB NOT NULL,
    reported INTEGER NOT NULL
);

-- Keep the promised execution time after an approval leaves its grace window.
CREATE TABLE IF NOT EXISTS chat_execution_plan (
    authority TEXT PRIMARY KEY,
    revision INTEGER NOT NULL,
    due_ms INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

-- Browser delivery and server execution can report the same missed action.
CREATE TABLE IF NOT EXISTS chat_missed_action (
    page TEXT NOT NULL,
    revision INTEGER NOT NULL,
    notice TEXT,
    line_index INTEGER,
    PRIMARY KEY (page, revision)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS chat_missed_action_detail (
    notice TEXT NOT NULL,
    line_index INTEGER NOT NULL,
    detail TEXT NOT NULL,
    PRIMARY KEY (notice, line_index)
) STRICT, WITHOUT ROWID;
