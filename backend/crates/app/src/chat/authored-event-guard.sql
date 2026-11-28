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

-- The new run and the disabled scenario must become visible together. On a
-- retry before the checkpoint, the reservation retains the intended run ID.
CREATE TRIGGER IF NOT EXISTS authored_once_start_disables_activation
AFTER INSERT ON checkpoints
WHEN NEW.revision = 1
BEGIN
    INSERT INTO authored_activation(actor,at_ms,name,commit_id,document,action)
    SELECT a.actor,o.fired_at_ms,a.name,a.commit_id,a.document,'disable'
    FROM authored_once_start o JOIN authored_schedule_start r USING(run)
    JOIN authored_activation a ON a.sequence=r.activation
    WHERE o.run=NEW.run;
END;
