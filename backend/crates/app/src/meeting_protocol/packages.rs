use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use cynosure_contract::channel::RunId;
use cynosure_memory_store::MemoryStore;
use cynosure_plugin_channels::PluginEndpoint;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior::Immediate, params};

use super::{
    ENDED, MeetingPackage,
    package::{Meeting, Status},
};
use crate::Result;

#[derive(Clone)]
pub(super) struct Packages(PathBuf);

impl Packages {
    pub(super) fn open(path: &Path) -> Result<Self> {
        let store = Self(path.into());
        store.connect()?.execute_batch(
            "CREATE TABLE IF NOT EXISTS meeting_package (
                meeting_id TEXT PRIMARY KEY,
                first_source TEXT NOT NULL UNIQUE,
                metadata TEXT NOT NULL,
                event_sequence INTEGER NOT NULL
            );",
        )?;
        Ok(store)
    }

    pub(super) fn connect(&self) -> Result<Connection> {
        let db = Connection::open(&self.0)?;
        db.busy_timeout(Duration::from_secs(5))?;
        Ok(db)
    }

    pub(super) async fn publish(
        &self,
        endpoint: PluginEndpoint,
        memory: std::sync::Arc<MemoryStore>,
        package: MeetingPackage,
        scope: Option<RunId>,
    ) -> Result<u64> {
        if package.status != Status::Complete {
            return Err("partial meeting package cannot start a protocol".into());
        }
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            let transcript = package.transcript()?;
            let first_source = transcript.source_id(0);
            let mut db = store.connect()?;
            let existing = |db: &Connection| -> Result<Option<u64>> {
                let receipt: Option<(String, i64)> = db.query_row(
                    "SELECT first_source, event_sequence FROM meeting_package WHERE meeting_id=?1",
                    [package.meeting_id()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                ).optional()?;
                match receipt {
                    Some((source, sequence)) if source == first_source => {
                        Ok(Some(sequence.try_into()?))
                    }
                    Some(_) => {
                        Err("meeting_id already belongs to a different complete package".into())
                    }
                    None => Ok(None),
                }
            };
            if let Some(sequence) = existing(&db)? {
                return Ok(sequence);
            }
            // Stage deterministic sources before publication. A retry can stage them again.
            if transcript.segment_count() == 0 && scope.is_some() {
                memory.put_source(&first_source, &serde_json::to_string(&package.meeting)?)?;
            }
            let value = transcript.stage(&memory)?;
            let tx = db.transaction_with_behavior(Immediate)?;
            if let Some(sequence) = existing(&tx)? {
                return Ok(sequence);
            }
            let sequence = endpoint.publish_event_in(&tx, ENDED.into(), scope, value)?;
            tx.execute(
                "INSERT INTO meeting_package VALUES (?1, ?2, ?3, ?4)",
                params![
                    package.meeting_id(),
                    first_source,
                    serde_json::to_string(&package.meeting)?,
                    i64::try_from(sequence)?
                ],
            )?;
            tx.commit()?;
            Ok(sequence)
        })
        .await?
    }

    pub(super) fn silent_meeting(&self, run: &RunId) -> Result<(String, Meeting)> {
        let (source, metadata): (String, String) = self.connect()?.query_row(
            "SELECT p.first_source, p.metadata FROM meeting_package p
             JOIN meeting_worker_scope s ON s.id=p.meeting_id WHERE s.run=?1",
            [&run.0],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok((source, serde_json::from_str(&metadata)?))
    }

    pub(super) fn metadata(&self, evidence: &super::Evidence<'_>) -> Result<Option<Meeting>> {
        let Some(first) = evidence.get("1") else {
            return Ok(None);
        };
        let metadata: Option<String> = self
            .connect()?
            .query_row(
                "SELECT metadata FROM meeting_package WHERE first_source=?1",
                [first.source],
                |row| row.get(0),
            )
            .optional()?;
        Ok(metadata.map(|s| serde_json::from_str(&s)).transpose()?)
    }
}
