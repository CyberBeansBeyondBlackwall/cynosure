use std::{collections::HashSet, path::Path, sync::mpsc, thread, time::Duration};

use cynosure_contract::{
    ContractFuture,
    channel::{Direction, Envelope, Payload, RunId, StreamKey},
    journal::{Checkpoint, CommitOutcome, CursorAdvance, CursorKey, Journal, Transition},
};
use futures_channel::oneshot;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    #[error("SQLite journal: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("journal JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("cannot start journal worker: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("journal worker stopped")]
    WorkerStopped,
    #[error("invalid journal operation: {0}")]
    Invalid(&'static str),
    #[error("journal sequence or revision exhausted SQLite's integer range")]
    Exhausted,
}

type Job = Box<dyn FnOnce(&mut Connection) + Send>;
type Result<T> = std::result::Result<T, JournalError>;

/// SQLite-backed journal. Operations run on a dedicated thread, independently
/// of the caller's async runtime. Dropping a future after submission does not
/// cancel the SQLite operation; reload durable state before retrying a write
/// whose outcome is unknown.
#[derive(Clone)]
pub struct SqliteJournal {
    jobs: mpsc::Sender<Job>,
}

impl SqliteJournal {
    /// Open or create the database. This initialization may block.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let mut db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        // EXTRA also syncs the parent directory after deleting a rollback journal.
        db.pragma_update(None, "synchronous", "EXTRA")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(include_str!("schema.sql"))?;
        tx.commit()?;
        let (jobs, receiver) = mpsc::channel::<Job>();
        thread::Builder::new()
            .name("sqlite-journal".into())
            .spawn(move || {
                for job in receiver {
                    job(&mut db);
                }
            })?;
        Ok(Self { jobs })
    }

    /// Seed a newly installed inbound reader at the stream's current tail.
    /// Call inside the same write transaction that makes the reader active.
    /// An existing reader is an error, not something to rewind.
    pub fn seed_inbound_reader(
        tx: &Transaction<'_>,
        reader: &str,
        plugin: &str,
    ) -> std::result::Result<(), JournalError> {
        tx.execute(
            "INSERT INTO cursors(reader,plugin,direction,sequence)
            SELECT ?1,plugin,direction,MAX(sequence) FROM messages
            WHERE plugin=?2 AND direction='inbound' GROUP BY plugin,direction",
            params![reader, plugin],
        )?;
        Ok(())
    }

    fn call<T: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> ContractFuture<'_, T> {
        Box::pin(async move {
            let (send, receive) = oneshot::channel();
            self.jobs
                .send(Box::new(move |db| {
                    let _ = send.send(op(db));
                }))
                .map_err(|_| JournalError::WorkerStopped)?;
            Ok(receive.await.map_err(|_| JournalError::WorkerStopped)??)
        })
    }
}

impl Journal for SqliteJournal {
    fn append(&self, stream: StreamKey, payload: Payload) -> ContractFuture<'_, Envelope> {
        self.call(move |db| {
            if stream.direction != Direction::Inbound || matches!(payload, Payload::Command { .. })
            {
                return Err(JournalError::Invalid(
                    "append only accepts inbound events or results",
                ));
            }
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let sequence = insert_message(&tx, &stream, &payload)?;
            tx.commit()?;
            Ok(Envelope {
                stream,
                sequence,
                payload,
            })
        })
    }

    fn read_after(
        &self,
        stream: StreamKey,
        after: u64,
        limit: usize,
    ) -> ContractFuture<'_, Vec<Envelope>> {
        self.call(move |db| {
            let Ok(after) = i64::try_from(after) else {
                return Ok(vec![]);
            };
            let limit = i64::try_from(limit).unwrap_or(i64::MAX);
            let mut stmt = db.prepare_cached(
                "SELECT sequence, payload FROM messages WHERE plugin = ?1 AND direction = ?2
                 AND sequence > ?3 ORDER BY sequence LIMIT ?4",
            )?;
            let mut rows = stmt.query(params![stream.plugin, direction(&stream), after, limit])?;
            let mut entries = Vec::new();
            while let Some(row) = rows.next()? {
                entries.push(Envelope {
                    stream: stream.clone(),
                    sequence: row.get::<_, i64>(0)? as u64,
                    payload: serde_json::from_str(&row.get::<_, String>(1)?)?,
                });
            }
            Ok(entries)
        })
    }

    fn cursor(&self, key: CursorKey) -> ContractFuture<'_, u64> {
        self.call(move |db| read_cursor(db, &key))
    }

    fn advance_cursor(&self, advance: CursorAdvance) -> ContractFuture<'_, bool> {
        self.call(move |db| {
            validate_advance(&advance)?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if !advance_cursor(&tx, &advance)? {
                return Ok(false);
            }
            tx.commit()?;
            Ok(true)
        })
    }

    fn load_checkpoint(&self, run: RunId) -> ContractFuture<'_, Option<Checkpoint>> {
        self.call(move |db| {
            let row: Option<(i64, String)> = db
                .query_row(
                    "SELECT revision, state FROM checkpoints WHERE run = ?1",
                    [&run.0],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            row.map(|(revision, state)| {
                Ok(Checkpoint {
                    run,
                    revision: revision as u64,
                    state: serde_json::from_str(&state)?,
                })
            })
            .transpose()
        })
    }

    fn checkpoint_runs(&self) -> ContractFuture<'_, Vec<RunId>> {
        self.call(|db| {
            let mut stmt = db.prepare_cached("SELECT run FROM checkpoints ORDER BY run")?;
            Ok(stmt
                .query_map([], |row| row.get(0).map(RunId))?
                .collect::<rusqlite::Result<_>>()?)
        })
    }

    fn commit(&self, transition: Transition) -> ContractFuture<'_, CommitOutcome> {
        self.call(move |db| commit(db, transition))
    }
}

fn direction(stream: &StreamKey) -> &'static str {
    match stream.direction {
        Direction::Inbound => "inbound",
        Direction::Outbound => "outbound",
    }
}

fn next_number(current: i64) -> Result<i64> {
    current.checked_add(1).ok_or(JournalError::Exhausted)
}

pub(crate) fn insert_message(
    tx: &Transaction<'_>,
    stream: &StreamKey,
    payload: &Payload,
) -> Result<u64> {
    let dir = direction(stream);
    let latest = tx.query_row(
        "SELECT COALESCE(MAX(sequence), 0) FROM messages WHERE plugin = ?1 AND direction = ?2",
        params![stream.plugin, dir],
        |row| row.get(0),
    )?;
    let sequence = next_number(latest)?;
    tx.execute(
        "INSERT INTO messages (plugin, direction, sequence, payload) VALUES (?1, ?2, ?3, ?4)",
        params![
            stream.plugin,
            dir,
            sequence,
            serde_json::to_string(payload)?
        ],
    )?;
    Ok(sequence as u64)
}

fn read_cursor(db: &Connection, key: &CursorKey) -> Result<u64> {
    Ok(db
        .query_row(
            "SELECT sequence FROM cursors WHERE reader = ?1 AND plugin = ?2 AND direction = ?3",
            params![key.reader, key.stream.plugin, direction(&key.stream)],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
        .unwrap_or(0) as u64)
}

pub(crate) fn validate_advance(advance: &CursorAdvance) -> Result<()> {
    if advance.through <= advance.expected {
        return Err(JournalError::Invalid("cursor must move forward"));
    }
    Ok(())
}

pub(crate) fn advance_cursor(tx: &Transaction<'_>, advance: &CursorAdvance) -> Result<bool> {
    let key = &advance.key;
    if read_cursor(tx, key)? != advance.expected {
        return Ok(false);
    }
    let dir = direction(&key.stream);
    let through = i64::try_from(advance.through)
        .map_err(|_| JournalError::Invalid("cursor target does not exist on this stream"))?;
    let exists: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM messages WHERE plugin = ?1 AND direction = ?2 AND sequence = ?3)",
        params![key.stream.plugin, dir, through], |row| row.get(0),
    )?;
    if !exists {
        return Err(JournalError::Invalid(
            "cursor target does not exist on this stream",
        ));
    }
    tx.execute(
        "INSERT INTO cursors (reader, plugin, direction, sequence) VALUES (?1, ?2, ?3, ?4)
                ON CONFLICT (reader, plugin, direction) DO UPDATE SET sequence = excluded.sequence",
        params![key.reader, key.stream.plugin, dir, through],
    )?;
    Ok(true)
}

fn commit(db: &mut Connection, transition: Transition) -> Result<CommitOutcome> {
    let mut seen = HashSet::new();
    for advance in &transition.cursors {
        validate_advance(advance)?;
        if !seen.insert(&advance.key) {
            return Err(JournalError::Invalid("duplicate cursor key in transition"));
        }
    }
    if transition
        .outbox
        .iter()
        .any(|command| command.invocation.run != transition.run)
    {
        return Err(JournalError::Invalid("command belongs to another run"));
    }
    // Take the writer lock before compare-and-swap reads, including across
    // separately opened journal handles. Dropping an uncommitted tx rolls back.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current: Option<i64> = tx
        .query_row(
            "SELECT revision FROM checkpoints WHERE run = ?1",
            [&transition.run.0],
            |row| row.get(0),
        )
        .optional()?;
    if current.map(|revision| revision as u64) != transition.expected_revision {
        return Ok(CommitOutcome::Conflict);
    }
    // An acknowledgment may only refer to already published input, not an
    // envelope inserted by this transition's outbox.
    for advance in &transition.cursors {
        if !advance_cursor(&tx, advance)? {
            return Ok(CommitOutcome::Conflict);
        }
    }
    let revision = next_number(current.unwrap_or(0))?;
    tx.execute("INSERT INTO checkpoints (run, revision, state) VALUES (?1, ?2, ?3)
                ON CONFLICT (run) DO UPDATE SET revision = excluded.revision, state = excluded.state",
        params![transition.run.0, revision, serde_json::to_string(&transition.state)?])?;
    for command in transition.outbox {
        insert_message(
            &tx,
            &StreamKey {
                plugin: command.node.plugin,
                direction: Direction::Outbound,
            },
            &Payload::Command {
                invocation: command.invocation,
                node: command.node.name,
                inputs: command.inputs,
            },
        )?;
    }
    tx.commit()?;
    Ok(CommitOutcome::Committed {
        revision: revision as u64,
    })
}
