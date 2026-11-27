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
    Result, UserHost, UserStorage,
    demo_import::{self, ReplayIntake},
};

const DB_APPLICATION_ID: i32 = 0x43595250; // CYRP
const DECISION_LIMIT: usize = 64;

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
    let db = std::path::absolute(db)?;
    prepare_db(&db)
        .map_err(|_| "cannot open replay state; use a new or existing replay-only DB")?;
    if has_failed_research(&db).map_err(|_| "cannot check prior mail research state")? {
        return Err("replay already has a terminal ingestion failure; preserve it and use a fresh replay-only DB (no verified rewind)".into());
    }
    let clock = Arc::new(ReplayClock(AtomicI64::new(millis(
        datetime!(2026-12-07 0:00 +03:00),
    ))));
    let storage = UserStorage::new(db, clock.clone())?;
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
    let host = UserHost::open_ingestion(&storage, model, max_steps)
        .map_err(|_| "cannot open mail ingestion host")?;
    if last.is_some() {
        host.drain_mail().await.map_err(
            |_| "previous replay delivery did not drain; stopped before the next release",
        )?;
    }

    let mut letters_released = 0;
    while let Some(at) = intake
        .next_received_at()
        .map_err(|_| "cannot read replay progress")?
    {
        clock.set(at);
        intake
            .release_next()
            .map_err(|_| "could not commit next replay delivery")?
            .ok_or("replay cursor reached an unexpected end")?;
        host.drain_mail()
            .await
            .map_err(|_| "replay delivery did not drain; stopped before the next release (local research reason codes in mail_ingestion_diagnostics_v1 when available)")?;
        letters_released += 1;
    }

    let decisions = host
        .list_mail_decisions(DECISION_LIMIT)
        .await
        .map_err(|_| "cannot summarize outstanding mail authorities")?;
    Ok(Report {
        letters_released,
        resumed: last.is_some(),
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

/// Never initialize or write through an existing path unless it is already a
/// replay DB. Persist the marked file atomically without replacing another DB.
fn prepare_db(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.is_file() {
                return Err("replay requires a regular DB file".into());
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let parent = path.parent().ok_or("replay DB needs a parent directory")?;
            fs::create_dir_all(parent)?;
            let file = tempfile::NamedTempFile::new_in(parent)?;
            let db = Connection::open(file.path())?;
            db.pragma_update(None, "application_id", DB_APPLICATION_ID)?;
            db.close().map_err(|(_, err)| err)?;
            file.persist_noclobber(path)?;
            return Ok(());
        }
        Err(err) => return Err(err.into()),
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let id: i32 = db.pragma_query_value(None, "application_id", |row| row.get(0))?;
    if id != DB_APPLICATION_ID {
        return Err("database was not created by replay".into());
    }
    Ok(())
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
