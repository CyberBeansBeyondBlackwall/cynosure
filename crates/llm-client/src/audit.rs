use std::{
    path::Path,
    sync::{Mutex, MutexGuard},
    time::Duration,
};

use cynosure_contract::channel::InvocationRef;
use rusqlite::{Connection, OpenFlags, params};

use crate::ThinkError;

pub(crate) struct Audit(Mutex<Connection>);

type Result<T> = std::result::Result<T, ThinkError>;

impl Audit {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        if !path.is_absolute() {
            return Err(ThinkError::Audit);
        }
        let db =
            Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(failed)?;
        db.busy_timeout(Duration::from_secs(5)).map_err(failed)?;
        db.pragma_update(None, "synchronous", "EXTRA")
            .map_err(failed)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS llm_tool_audit (
            seq INTEGER PRIMARY KEY,
            run_id TEXT NOT NULL,
            invocation_id TEXT NOT NULL,
            attempt_id TEXT NOT NULL,
            step INTEGER NOT NULL,
            call INTEGER NOT NULL,
            tool TEXT NOT NULL,
            outcome TEXT NOT NULL CHECK (outcome IN ('started', 'ok', 'error')),
            started_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            finished_at TEXT,
            UNIQUE (run_id, invocation_id, attempt_id, step, call)
        ) STRICT;",
        )
        .map_err(failed)?;
        Ok(Self(Mutex::new(db)))
    }

    fn connection(&self) -> Result<MutexGuard<'_, Connection>> {
        self.0.lock().map_err(|_| ThinkError::Audit)
    }

    pub(crate) fn attempt(&self) -> Result<String> {
        self.connection()?
            .query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))
            .map_err(failed)
    }

    pub(crate) fn start(
        &self,
        invocation: &InvocationRef,
        attempt: &str,
        step: u32,
        call: u32,
        tool: &'static str,
    ) -> Result<i64> {
        let db = self.connection()?;
        db.execute("INSERT INTO llm_tool_audit (run_id, invocation_id, attempt_id, step, call, tool, outcome)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'started')", params![invocation.run.0, invocation.invocation.0, attempt, step, call, tool]).map_err(failed)?;
        Ok(db.last_insert_rowid())
    }

    pub(crate) fn finish(&self, seq: i64, ok: bool) -> Result<()> {
        let changed = self.connection()?.execute("UPDATE llm_tool_audit SET outcome = ?1, finished_at = CURRENT_TIMESTAMP WHERE seq = ?2 AND outcome = 'started'",
            params![if ok { "ok" } else { "error" }, seq]).map_err(failed)?;
        if changed != 1 {
            return Err(ThinkError::Audit);
        }
        Ok(())
    }
}

fn failed(_: rusqlite::Error) -> ThinkError {
    ThinkError::Audit
}
