//! Trusted local producer for the normal `mail.received` stream.
use std::{ops::RangeInclusive, time::Duration};

use cynosure_plugin_channels::PluginEndpoint;
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};

use super::*;

/// Receipt for a committed delivery. `sequence` is its normal ingress journal
/// sequence, not an acknowledgement by any consumer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleasedLetter {
    pub archive_id: String,
    pub received_at: OffsetDateTime,
    pub sequence: u64,
    /// One-based position in the selected chronology (not the archive ID).
    pub ordinal: usize,
}

/// One chronological intake per dedicated scoped DB. Do not use another mail
/// producer with that DB. The private archive stays outside the host and this
/// handle must not be passed to a model or a server route.
pub struct ReplayIntake {
    // Same lock as the bulk and static importers, held until this handle drops.
    lock: Arc<File>,
    path: std::path::PathBuf,
    db: Connection,
    memory: Arc<MemoryStore>,
    endpoint: PluginEndpoint,
    letters: Vec<Letter>,
}

impl ReplayIntake {
    /// Open or resume after `import_static_with_storage`. The inclusive dates
    /// are Moscow civil dates. Reopening requires the same static facts, range
    /// and ordered allowlisted deliveries. Excluded rows and evaluation labels
    /// are not part of the replay identity.
    pub fn open(
        archive: &Path,
        storage: &UserStorage,
        dates: RangeInclusive<Date>,
    ) -> Result<Self> {
        if dates.is_empty() {
            return Err("empty or inverted replay date range".into());
        }
        let mut zip = open_archive(archive)?;
        let plan = Plan::load_static(&mut zip)?;
        plan.check_profile(storage)?;
        let static_digest = plan.digest(true)?;
        let mut letters = Letter::load(&mut zip)?;
        letters.retain(|letter| dates.contains(&letter.received_at.date()));
        letters.sort_unstable_by(|a, b| (a.received_at, &a.id).cmp(&(b.received_at, &b.id)));
        // One fingerprint for the entire selection (not a persisted future mail index).
        let mut hash = Sha256::new();
        hash.update(dates.start().to_julian_day().to_be_bytes());
        hash.update(dates.end().to_julian_day().to_be_bytes());
        for letter in &letters {
            hash.update((letter.original.len() as u64).to_be_bytes());
            hash.update(letter.original.as_bytes());
        }
        let digest = format!("{:x}", hash.finalize());

        let (lock, path) = import_lock(storage)?;
        let memory = storage.open_memory()?;
        let reader = memory.reader();
        if reader.source(STARTED)?.as_deref() != Some(&static_digest)
            || reader.source(COMPLETE)?.as_deref() != Some(&static_digest)
        {
            return Err("replay requires a completed matching static import".into());
        }
        let endpoint = mail::register(&mut storage.open_channels()?)?;
        let db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS demo_mail_replay_v1 (
                singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                selection TEXT NOT NULL,
                released INTEGER NOT NULL CHECK (released >= 0),
                last_sequence INTEGER,
                CHECK ((released = 0) = (last_sequence IS NULL))
             ) STRICT;",
        )?;
        db.execute(
            "INSERT INTO demo_mail_replay_v1 VALUES (1, ?1, 0, NULL)
             ON CONFLICT(singleton) DO NOTHING",
            [&digest],
        )?;
        let matching: bool = db.query_row(
            "SELECT selection = ?1 FROM demo_mail_replay_v1 WHERE singleton = 1",
            [&digest],
            |r| r.get(0),
        )?;
        if !matching {
            return Err("different mail replay selection; use another scoped database".into());
        }
        Ok(Self {
            lock: Arc::new(lock),
            path,
            db,
            memory,
            endpoint,
            letters,
        })
    }

    pub(crate) fn lock_for(&self, storage: &UserStorage) -> Result<Arc<File>> {
        if fs::canonicalize(&storage.path)? != self.path {
            return Err("replay intake lock belongs to another database".into());
        }
        Ok(self.lock.clone())
    }

    /// Timing only: set the replay clock to this instant before releasing the
    /// next letter. Does not publish an event or expose a future ID or body.
    pub fn next_received_at(&self) -> Result<Option<OffsetDateTime>> {
        let (released, _) = self.progress()?;
        Ok(self.letters.get(released).map(|letter| letter.received_at))
    }

    /// On restart, restore the clock to this receipt's time and drain the
    /// normal ingress before advancing. This is not the consumer's cursor.
    pub fn last_released(&self) -> Result<Option<ReleasedLetter>> {
        let (released, sequence) = self.progress()?;
        Ok(sequence.map(|seq| self.letters[released - 1].receipt(seq, released)))
    }

    pub(crate) fn matches_frontier(
        &self,
        event: &cynosure_contract::types::Bindings,
    ) -> Result<bool> {
        let (released, _) = self.progress()?;
        let Some(letter) = released.checked_sub(1).and_then(|i| self.letters.get(i)) else {
            return Ok(false);
        };
        Ok(
            matches!(&letter.value, Value::Record(fields) if fields == event)
                && self.memory.reader().source(&letter.source)?.as_deref()
                    == Some(&letter.original),
        )
    }

    /// Publish exactly one `mail.received` in selection order, or `None` at
    /// exhaustion. The caller must drain normal ingress before advancing the
    /// clock or calling again. This does not run or acknowledge the consumer.
    ///
    /// First register the current original using the ordinary immutable source
    /// API. If interrupted after that write, the current source can already be
    /// read, but retry reuses it and no later sources have been written. The
    /// event and replay cursor commit together; a retry never re-appends an
    /// already committed delivery. After an uncertain outcome, consult
    /// `last_released` and drain before calling again.
    pub fn release_next(&mut self) -> Result<Option<ReleasedLetter>> {
        if crate::triage::replay::pending_recovery(&self.path)? {
            return Err("cannot release later mail while the reserved retry is unsettled".into());
        }
        let (released, _) = self.progress()?;
        let Some(letter) = self.letters.get(released) else {
            return Ok(None);
        };
        self.memory.put_source(&letter.source, &letter.original)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let sequence = self.endpoint.publish_event_in(
            &tx,
            mail::RECEIVED.into(),
            None,
            letter.value.clone(),
        )?;
        if tx.execute(
            "UPDATE demo_mail_replay_v1 SET released = released + 1, last_sequence = ?1
             WHERE singleton = 1 AND released = ?2",
            params![i64::try_from(sequence)?, i64::try_from(released)?],
        )? != 1
        {
            return Err("mail replay cursor changed unexpectedly".into());
        }
        tx.commit()?;
        Ok(Some(letter.receipt(sequence, released + 1)))
    }

    fn progress(&self) -> Result<(usize, Option<u64>)> {
        let (released, seq) = self.db.query_row(
            "SELECT released, last_sequence FROM demo_mail_replay_v1 WHERE singleton = 1",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?)),
        )?;
        let released = usize::try_from(released)?;
        let seq = seq.map(u64::try_from).transpose()?;
        if released > self.letters.len() || (released == 0) != seq.is_none() {
            return Err("invalid mail replay cursor".into());
        }
        Ok((released, seq))
    }
}

impl Letter {
    fn receipt(&self, sequence: u64, ordinal: usize) -> ReleasedLetter {
        ReleasedLetter {
            archive_id: self.id.clone(),
            received_at: self.received_at,
            sequence,
            ordinal,
        }
    }
}
