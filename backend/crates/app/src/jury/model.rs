use std::{path::PathBuf, sync::Arc, time::Duration};

use cynosure_contract::channel::InvocationRef;
use cynosure_llm_client::{CallObserver, ThinkError};
use rusqlite::{Connection, TransactionBehavior, params};

pub(crate) struct Budget {
    pub database: PathBuf,
    pub actor: String,
    pub hourly: u32,
}

impl CallObserver for Budget {
    fn start(&self, _: &InvocationRef, _: &str) -> Result<(), ThinkError> {
        self.reserve(now())
            .map_err(|_| ThinkError::Audit)?
            .then_some(())
            .ok_or(ThinkError::HourlyLimit)
    }
}

impl Budget {
    fn reserve(&self, now: i64) -> rusqlite::Result<bool> {
        let mut conn = connect(&self.database)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let oldest = now - 3600;
        tx.execute("DELETE FROM call_budget WHERE at <= ?1", [oldest])?;
        let used: u32 = tx.query_row(
            "SELECT count(*) FROM call_budget WHERE actor=?1",
            [&self.actor],
            |row| row.get(0),
        )?;
        if used >= self.hourly {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO call_budget (actor, at) VALUES (?1,?2)",
            params![self.actor, now],
        )?;
        tx.commit()?;
        Ok(true)
    }
}

pub(crate) fn connect(path: &std::path::Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    Ok(conn)
}

pub(crate) fn now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

pub(crate) fn observer(database: PathBuf, actor: String, hourly: u32) -> Arc<dyn CallObserver> {
    Arc::new(Budget {
        database,
        actor,
        hourly,
    })
}
