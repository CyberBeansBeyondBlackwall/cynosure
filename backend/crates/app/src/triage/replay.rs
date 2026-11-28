//! Local chronological driver for the normal mail ingestion executor.

use std::{
    fs,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
};

use cynosure_contract::clock::Clock;
use cynosure_llm_client::ModelStep;
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use time::{
    OffsetDateTime,
    macros::{date, datetime},
};

use crate::{
    MailDrainError, Result, UserHost, UserStorage,
    demo_import::{self, ReplayIntake},
    triage::ingest::{recovery, visibility},
};

const DB_APPLICATION_ID: i32 = 0x43595250; // CYRP
const DECISION_LIMIT: usize = 64;
pub use visibility::{RepeatVisibility, VisibilityOutcome};

#[derive(Clone, Copy, Debug)]
enum DrainBoundary {
    PreviousFrontier,
    PostRelease,
}

/// Neither the replay receipt nor the underlying adapter error is printable
/// here: both can contain private data. Both boundaries have a durable receipt.
struct ReplayDrainError {
    boundary: DrainBoundary,
    ordinal: usize,
    drain: MailDrainError,
}

impl std::fmt::Display for ReplayDrainError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "mail replay stopped before the next release: boundary={:?} ordinal={} release_committed=true {}",
            self.boundary, self.ordinal, self.drain
        )
    }
}

impl std::fmt::Debug for ReplayDrainError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl std::error::Error for ReplayDrainError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.drain)
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Report {
    /// Deliveries newly published and drained on this invocation.
    pub letters_released: usize,
    /// True when a previous receipt's time was restored and its ingress drained.
    pub resumed: bool,
    /// Outstanding mail authorities, not the number of projected cards.
    /// A value of 64 means at least 64 (the host's listing limit).
    pub open_mail_authorities: usize,
    /// Repeats attached to the listed open authorities only.
    pub repeats_on_listed_authorities: u64,
    /// Freshly researched deliveries in this invocation, in analysis order. No backfill.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repeat_visibility: Option<Vec<RepeatVisibility>>,
}

/// Replay December 7–9, 2026 inclusive (Moscow civil dates). Use the same
/// archive and replay-only DB to resume. Do not open the DB in any other host
/// or producer while replaying. Call from a multithreaded Tokio runtime.
/// The caller supplies the model; this driver never configures a provider.
pub async fn run(
    archive: &Path,
    db: &Path,
    model: Arc<dyn ModelStep>,
    max_steps: u32,
) -> Result<Report> {
    run_with_repeat_visibility(archive, db, model, max_steps, false).await
}

/// Opt in to counts and outcomes only; no authority IDs, text, or stored trace.
pub async fn run_with_repeat_visibility(
    archive: &Path,
    db: &Path,
    model: Arc<dyn ModelStep>,
    max_steps: u32,
    diagnose_repeat_visibility: bool,
) -> Result<Report> {
    run_configured(
        archive,
        db,
        model,
        max_steps,
        diagnose_repeat_visibility,
        false,
    )
    .await
}

pub const REGULAR_DAY_MAX_STEPS: u32 = 8;

pub async fn run_regular_day(
    archive: &Path,
    db: &Path,
    model: Arc<dyn ModelStep>,
    max_steps: u32,
) -> Result<Report> {
    run_configured(archive, db, model, max_steps, true, true).await
}

async fn run_configured(
    archive: &Path,
    db: &Path,
    model: Arc<dyn ModelStep>,
    max_steps: u32,
    diagnose_repeat_visibility: bool,
    regular_day: bool,
) -> Result<Report> {
    let db = std::path::absolute(db)?;
    prepare_db(&db)
        .map_err(|_| "cannot open replay state; use a new or existing replay-only DB")?;
    if (has_failed_research(&db).and_then(|failed| Ok(failed || pending_recovery(&db)?)))
        .map_err(|_| "cannot check prior mail research state")?
    {
        return Err("replay has a terminal ingestion failure; normal replay will not advance (an eligible pre-plan failure requires explicit frontier retry)".into());
    }
    if !regular_day && crate::demo_starters::is_regular_day(&db)? {
        return Err("resume this replay with --regular-day".into());
    }
    let clock = Arc::new(ReplayClock(AtomicI64::new(millis(
        datetime!(2026-12-07 0:00 +03:00),
    ))));
    let storage = UserStorage::new(db, clock.clone())?;
    let storage = if regular_day {
        crate::demo_starters::configure(storage.with_demo_replay())?
    } else {
        storage
    };
    demo_import::import_static_with_storage(archive, &storage)
        .await
        .map_err(|_| "replay static import failed; check archive and replay DB")?;
    let mut intake = ReplayIntake::open(
        archive,
        &storage,
        date!(2026 - 12 - 07)..=date!(2026 - 12 - 09),
    )
    .map_err(|_| "cannot open mail replay; check archive, selection, and DB lock")?;
    let last = intake
        .last_released()
        .map_err(|_| "cannot read replay progress")?;
    if let Some(receipt) = &last {
        clock.set(receipt.received_at);
    }
    let host = UserHost::open_replay_ingestion(
        &storage,
        model,
        max_steps,
        &intake,
        diagnose_repeat_visibility,
    )
    .map_err(|_| "cannot open mail ingestion host")?;
    if regular_day {
        if last.is_none() {
            crate::demo_starters::accept(&host).await?;
        } else if host.workflow_rules(crate::demo_starters::ACTOR)?.is_empty() {
            return Err("regular-day starter acceptance must precede mail replay".into());
        }
    }
    if let Some(receipt) = &last {
        host.drain_mail().await.map_err(|drain| ReplayDrainError {
            boundary: DrainBoundary::PreviousFrontier,
            ordinal: receipt.ordinal,
            drain,
        })?;
        if regular_day {
            crate::demo_starters::drain(&host).await?;
        }
    }

    let mut letters_released = 0;
    while let Some(at) = intake
        .next_received_at()
        .map_err(|_| "cannot read replay progress")?
    {
        clock.set(at);
        let receipt = intake
            .release_next()
            .map_err(|_| "could not commit next replay delivery")?
            .ok_or("replay cursor reached an unexpected end")?;
        host.drain_mail().await.map_err(|drain| ReplayDrainError {
            boundary: DrainBoundary::PostRelease,
            ordinal: receipt.ordinal,
            drain,
        })?;
        if regular_day {
            crate::demo_starters::drain(&host).await?;
        }
        letters_released += 1;
    }

    report(&host, letters_released, last.is_some()).await
}

/// Retry the exact named frontier of an existing replay. Never release another
/// delivery. Run again with the same ID only if interrupted; use ordinary replay
/// after success. No other host or producer may use the database concurrently.
pub async fn retry_frontier(
    archive: &Path,
    db: &Path,
    expected_id: &str,
    model: Arc<dyn ModelStep>,
    max_steps: u32,
) -> Result<Report> {
    let db = std::path::absolute(db)?;
    check_db(&db).map_err(|_| "retry requires an existing replay-only DB")?;
    let clock = Arc::new(ReplayClock(AtomicI64::new(0)));
    let regular_day = crate::demo_starters::is_regular_day(&db)?;
    let storage = UserStorage::new(db, clock.clone())?;
    let storage = if regular_day {
        crate::demo_starters::configure(storage.with_demo_replay())?
    } else {
        storage
    };
    let intake = ReplayIntake::open(
        archive,
        &storage,
        date!(2026 - 12 - 07)..=date!(2026 - 12 - 09),
    )
    .map_err(|_| "cannot open mail replay; check archive, selection, and DB lock")?;
    let receipt = intake
        .last_released()?
        .filter(|r| r.archive_id == expected_id)
        .ok_or("requested letter is not the replay frontier")?;
    clock.set(receipt.received_at);
    let host = UserHost::open_replay_ingestion(&storage, model, max_steps, &intake, false)
        .map_err(|_| "cannot open mail ingestion host")?;
    recovery::retry(&host, &intake, expected_id).await?;
    if regular_day {
        crate::demo_starters::drain(&host).await?;
    }
    report(&host, 0, true).await
}

async fn report(host: &UserHost, letters_released: usize, resumed: bool) -> Result<Report> {
    let decisions = host
        .list_mail_decisions(DECISION_LIMIT)
        .await
        .map_err(|_| "cannot summarize outstanding mail authorities")?;
    Ok(Report {
        repeat_visibility: visibility::read_report(host).await?,
        letters_released,
        resumed,
        open_mail_authorities: decisions.len(),
        repeats_on_listed_authorities: decisions
            .iter()
            .filter_map(|d| d.repeats.as_ref())
            .map(|repeat| u64::from(repeat.count))
            .sum(),
    })
}

// Check before static import. A terminal executor result cannot be retried by
// resetting an ingestion row: that would leave the journal/cursors unchanged.
fn has_failed_research(path: &Path) -> Result<bool> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='mail_ingestion_v1')",
        [], |row| row.get(0),
    )?;
    Ok(exists
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM mail_ingestion_v1 WHERE status='failed')",
            [],
            |row| row.get(0),
        )?)
}

pub(crate) fn pending_recovery(path: &Path) -> Result<bool> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='mail_ingestion_recovery_v1')",
        [], |row| row.get(0),
    )?;
    Ok(exists
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM mail_ingestion_recovery_v1 WHERE settled=0)",
            [],
            |row| row.get(0),
        )?)
}

/// Never initialize or write through an existing path unless it is already a
/// replay DB. Persist the marked file atomically without replacing another DB.
fn prepare_db(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => check_db(path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let parent = path.parent().ok_or("replay DB needs a parent directory")?;
            fs::create_dir_all(parent)?;
            let file = tempfile::NamedTempFile::new_in(parent)?;
            let db = Connection::open(file.path())?;
            db.pragma_update(None, "application_id", DB_APPLICATION_ID)?;
            db.close().map_err(|(_, err)| err)?;
            file.persist_noclobber(path)?;
            Ok(())
        }
        Err(err) => Err(err.into()),
    }
}

fn check_db(path: &Path) -> Result<()> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err("replay requires a regular DB file".into());
    }
    if !is_replay_db(path)? {
        return Err("database was not created by replay".into());
    }
    Ok(())
}

pub(crate) fn is_replay_db(path: &Path) -> Result<bool> {
    match fs::metadata(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err.into()),
        Ok(_) => (),
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let id: i32 = db.pragma_query_value(None, "application_id", |row| row.get(0))?;
    Ok(id == DB_APPLICATION_ID)
}

struct ReplayClock(AtomicI64);

impl ReplayClock {
    fn set(&self, at: OffsetDateTime) {
        self.0.store(millis(at), Ordering::Relaxed);
    }
}

impl Clock for ReplayClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::Relaxed)
    }
}

fn millis(at: OffsetDateTime) -> i64 {
    at.unix_timestamp_nanos().div_euclid(1_000_000) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_state_only_resumes_replay_databases() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ordinary = dir.path().join("ordinary.sqlite");
        Connection::open(&ordinary)?.execute_batch("CREATE TABLE untouched (id INTEGER)")?;
        let before = fs::read(&ordinary)?;
        assert!(prepare_db(&ordinary).is_err());
        assert_eq!(fs::read(ordinary)?, before);

        let replay = dir.path().join("replay.sqlite");
        prepare_db(&replay)?;
        prepare_db(&replay)?;
        Ok(())
    }

    #[test]
    fn terminal_legacy_research_is_detected_without_rewriting_the_db() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let replay = dir.path().join("replay.sqlite");
        prepare_db(&replay)?;
        assert!(!has_failed_research(&replay)?);
        Connection::open(&replay)?.execute_batch(
            "CREATE TABLE mail_ingestion_v1 (status TEXT);
             INSERT INTO mail_ingestion_v1 VALUES ('applied'),('failed');",
        )?;
        let before = fs::read(&replay)?;
        assert!(has_failed_research(&replay)?);
        assert_eq!(fs::read(&replay)?, before);
        Ok(())
    }
}
