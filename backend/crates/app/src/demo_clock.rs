use std::{path::Path, sync::Arc, time::Duration};

use cynosure_contract::clock::Clock;
use rusqlite::{Connection, OpenFlags, params};
use time::macros::datetime;

use crate::Result;

pub(crate) const START_MS: i64 = datetime!(2026-12-10 08:30 +03:00).unix_timestamp() * 1000;

pub(crate) fn regular_day(path: &Path, wall: Arc<dyn Clock>) -> Result<Arc<dyn Clock>> {
    for_copy(path, wall.clone(), wall.now_ms(), START_MS, false)
}

struct OffsetClock {
    wall: Arc<dyn Clock>,
    offset_ms: i64,
}

impl Clock for OffsetClock {
    fn now_ms(&self) -> i64 {
        self.wall.now_ms() + self.offset_ms
    }

    fn offset_ms(&self) -> i64 {
        self.offset_ms
    }
}

/// Install the setting for this copy. On reopen, retain the stored offset.
/// For copies made before the setting existed, the caller supplies the old anchor.
pub(crate) fn for_copy(
    path: &Path,
    wall: Arc<dyn Clock>,
    opened_ms: i64,
    demo_start_ms: i64,
    reset: bool,
) -> Result<Arc<dyn Clock>> {
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.busy_timeout(Duration::from_secs(5))?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS user_clock_settings (
            singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
            offset_ms INTEGER NOT NULL
        ) STRICT;",
    )?;
    tx.execute(
        "INSERT INTO user_clock_settings VALUES (1, ?1)
         ON CONFLICT (singleton) DO UPDATE SET offset_ms = excluded.offset_ms WHERE ?2",
        params![demo_start_ms - opened_ms, reset],
    )?;
    let offset_ms = tx.query_row(
        "SELECT offset_ms FROM user_clock_settings WHERE singleton = 1",
        [],
        |row| row.get(0),
    )?;
    tx.commit()?;
    Ok(Arc::new(OffsetClock { wall, offset_ms }))
}
