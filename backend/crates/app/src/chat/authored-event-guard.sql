-- The journal and chat share the user database. A driver can lose to a
-- profile update after reserving a pin but before committing its checkpoint.
-- Reject the entire start transaction, including its cursor advance, then.
CREATE TRIGGER IF NOT EXISTS authored_event_start_requires_current_activation
BEFORE INSERT ON checkpoints
WHEN NEW.revision = 1 AND EXISTS (
    SELECT 1 FROM authored_event_reservation AS r
    JOIN authored_activation AS a ON a.sequence = r.activation
    WHERE r.run = NEW.run AND EXISTS (
        SELECT 1 FROM authored_activation AS newer
        WHERE newer.actor = a.actor AND newer.name = a.name AND newer.sequence > a.sequence
    )
)
BEGIN
    SELECT RAISE(ABORT, 'authored activation is no longer current');
END;

CREATE TRIGGER IF NOT EXISTS authored_schedule_start_requires_current_activation
BEFORE INSERT ON checkpoints
WHEN NEW.revision = 1 AND EXISTS (
    SELECT 1 FROM authored_schedule_start AS r
    JOIN authored_activation AS a ON a.sequence = r.activation
    WHERE r.run = NEW.run AND EXISTS (
        SELECT 1 FROM authored_activation AS newer
        WHERE newer.actor = a.actor AND newer.name = a.name AND newer.sequence > a.sequence
    )
)
BEGIN
    SELECT RAISE(ABORT, 'authored schedule is no longer current');
END;
