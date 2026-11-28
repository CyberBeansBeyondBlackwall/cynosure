//! One explicitly selected, pre-plan invalid-tool recovery in a replay DB.
use cynosure_contract::{channel::RunId, journal::CursorKey};
use cynosure_flow_executor::{Error as FlowError, Start, Status};
use rusqlite::{OptionalExtension, TransactionBehavior};

use super::*;
use crate::{demo_import::ReplayIntake, triage};

const REASON: &str = "mail research failed [invalid_tool_call]";

struct Permit<'a>(&'a Mutex<Option<RunId>>);
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        *self.0.lock().expect("mail recovery permit") = None;
    }
}

fn stream() -> StreamKey {
    StreamKey {
        plugin: mail::PLUGIN.into(),
        direction: Direction::Inbound,
    }
}

pub(crate) async fn inbound(host: &UserHost, sequence: u64) -> Result<Option<Bindings>> {
    if sequence == 0 {
        return Ok(None);
    }
    let row = host
        .journal
        .read_after(stream(), sequence - 1, 1)
        .await?
        .pop();
    Ok(match row {
        Some(row) if row.sequence == sequence => match row.payload {
            Payload::Event {
                event,
                run: None,
                value: Value::Record(fields),
            } if event == mail::RECEIVED => Some(fields),
            _ => None,
        },
        _ => None,
    })
}

pub(crate) async fn retry(host: &UserHost, intake: &ReplayIntake, expected_id: &str) -> Result<()> {
    let ingest = host
        .ingestion
        .as_ref()
        .ok_or("observed ingestion is not installed")?;
    let receipt = intake
        .last_released()?
        .filter(|r| r.archive_id == expected_id)
        .ok_or("requested letter is not the replay frontier")?;
    let sequence = receipt.sequence;
    let event = inbound(host, sequence)
        .await?
        .ok_or("missing original inbound mail event")?;
    if !intake.matches_frontier(&event)?
        || host.clock.now_ms()
            != receipt
                .received_at
                .unix_timestamp_nanos()
                .div_euclid(1_000_000) as i64
        || host
            .journal
            .cursor(CursorKey {
                reader: triage::READER.into(),
                stream: stream(),
            })
            .await?
            != sequence
        || !host
            .journal
            .read_after(stream(), sequence, 1)
            .await?
            .is_empty()
    {
        return Err("recovery requires the exact latest released and consumed mail event".into());
    }
    let source = as_text(&event["source"]).to_owned();
    let original = RunId(format!("{}:{sequence}", host.mail_run_prefix));
    if !matches!(host.status(&original).await?, Status::Failed { message } if message == REASON) {
        return Err(
            "original mail checkpoint is not the eligible terminal research failure".into(),
        );
    }
    let revision = host
        .chat
        .checkpoint_revision(&original)?
        .ok_or("missing original checkpoint")?;
    // Do not drive any other run in retry mode. Other unsettled or failed mail
    // makes this database ineligible, even if this letter by itself qualifies.
    for run in host.executor.runs().await? {
        if run != original && host.is_mail_run(&run) && !settled_status(&host.status(&run).await?) {
            return Err("another mail checkpoint has not settled".into());
        }
    }
    let run = ingest.reserve(
        &source,
        &fingerprint(&event)?,
        sequence,
        &original,
        revision,
    )?;
    {
        let mut permit = ingest.recovery_permit.lock().expect("mail recovery permit");
        if permit.is_some() {
            return Err("mail retry driver already active".into());
        }
        *permit = Some(run.clone());
    }
    let _permit = Permit(&ingest.recovery_permit);
    resume(host, ingest, &run, event).await?;
    ingest.settle(&source, &run, &original, revision)?;
    crate::chat::sync(host).await?;
    Ok(())
}

async fn resume(host: &UserHost, ingest: &Ingestion, run: &RunId, event: Bindings) -> Result<()> {
    match host.executor.status(run).await {
        Err(FlowError::MissingRun) => {
            let mut manual_v1 = flow();
            manual_v1.trigger = Trigger::Manual;
            host.start(
                run.clone(),
                manual_v1,
                Start::Manual([("event".into(), Value::Record(event))].into()),
            )
            .await?;
        }
        status => {
            status?;
        }
    }
    for _ in 0..128 {
        let status = host.status(run).await?;
        if settled_status(&status) {
            return Ok(());
        }
        if matches!(status, Status::Failed { .. }) {
            return Err("reserved mail retry failed; stopped without advancing replay".into());
        }
        host.poll_run(run).await?;
        host.dispatch_mail_retry(run).await?;
        ingest.dispatch_only(host, Some(run)).await?;
    }
    Err("reserved mail retry did not settle within the local drain budget".into())
}

fn settled_status(status: &Status) -> bool {
    matches!(
        status,
        Status::Completed { .. }
            | Status::AwaitingApproval(_)
            | Status::ApprovalGrace { .. }
            | Status::Denied
    )
}

impl Ingestion {
    fn reserve(
        &self,
        source: &str,
        fingerprint: &str,
        sequence: u64,
        original: &RunId,
        revision: i64,
    ) -> Result<RunId> {
        let sequence = i64::try_from(sequence)?;
        let mut db = self.db.lock().expect("mail ingestion db");
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some((run, settled, same)) = tx
            .query_row(
                "SELECT run,settled,source=?1 AND fingerprint=?2 AND sequence=?3
                          AND original_run=?4 AND original_revision=?5
             FROM mail_ingestion_recovery_v1 WHERE singleton=1",
                params![source, fingerprint, sequence, original.0, revision],
                |r| Ok((RunId(r.get(0)?), r.get::<_, bool>(1)?, r.get::<_, bool>(2)?)),
            )
            .optional()?
        {
            if !same || settled {
                return Err("database already has a different or settled mail retry".into());
            }
            return Ok(run);
        }
        let owner: Option<String> = tx.query_row(
            "SELECT owner FROM mail_ingestion_v1 WHERE source=?1 AND fingerprint=?2
             AND status='failed' AND plan IS NULL AND research_error=?3
             AND NOT EXISTS (SELECT 1 FROM mail_ingestion_v1 WHERE source<>?1 AND status<>'applied')",
            params![source, fingerprint, REASON], |r| r.get(0),
        ).optional()?;
        let owner = owner.ok_or("no matching failed pre-plan research row")?;
        let invocation: InvocationRef = serde_json::from_str(&owner)?;
        let eligible: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM messages WHERE plugin=?1 AND direction='inbound'
                  AND json_extract(payload,'$.kind')='result'
                  AND json_extract(payload,'$.invocation.run')=?2
                  AND json_extract(payload,'$.invocation.invocation')=?3
                  AND json_extract(payload,'$.outcome.status')='failed'
                  AND json_extract(payload,'$.outcome.message')=?4)
              AND (SELECT count(*) FROM mail_ingestion_attempt_v1 WHERE source=?5) < ?6
              AND EXISTS (SELECT 1 FROM mail_ingestion_attempt_v1 WHERE source=?5 AND status='failed')
              AND NOT EXISTS (SELECT 1 FROM mail_ingestion_attempt_v1 WHERE source=?5 AND status IN ('accepted','running'))
              AND NOT EXISTS (SELECT 1 FROM mail_decision_repeat WHERE letter_source=?5)
              AND NOT EXISTS (SELECT 1 FROM todo_item WHERE source=?5)
              AND NOT EXISTS (SELECT 1 FROM todo_mail_repeat WHERE letter_source=?5)
              AND NOT EXISTS (SELECT 1 FROM memory_event WHERE source=?5)",
            params![PLUGIN, original.0, invocation.invocation.0, REASON, source, MAX_PROCESS_ATTEMPTS], |r| r.get(0),
        )?;
        if invocation.run != *original || !eligible {
            return Err(
                "mail failure has effects, lacks matching provenance, or has no attempt budget"
                    .into(),
            );
        }
        let run = RunId(format!("mail-recovery-v1:{}", uuid::Uuid::new_v4()));
        tx.execute(
            "INSERT INTO mail_ingestion_recovery_v1
             (source,singleton,sequence,fingerprint,original_run,original_revision,original_owner,run)
             VALUES (?1,1,?2,?3,?4,?5,?6,?7)",
            params![source, sequence, fingerprint, original.0, revision, owner, run.0],
        )?;
        tx.commit()?;
        Ok(run)
    }

    pub(super) fn retry_sequence(
        &self,
        run: &RunId,
        source: &str,
        fingerprint: &str,
    ) -> Result<Option<u64>> {
        if self
            .recovery_permit
            .lock()
            .expect("mail recovery permit")
            .as_ref()
            != Some(run)
        {
            return Ok(None);
        }
        let db = self.db.lock().expect("mail ingestion db");
        let sequence = db
            .query_row(
                "SELECT r.sequence FROM mail_ingestion_recovery_v1 r JOIN checkpoints c
             ON c.run=r.original_run AND c.revision=r.original_revision
             WHERE r.run=?1 AND r.source=?2 AND r.fingerprint=?3 AND r.settled=0",
                params![run.0, source, fingerprint],
                |r| r.get::<_, i64>(0),
            )
            .optional()?;
        Ok(sequence.map(u64::try_from).transpose()?)
    }

    pub(super) fn transfer(
        &self,
        db: &Connection,
        invocation: &InvocationRef,
        source: &str,
        fingerprint: &str,
        owner: &str,
    ) -> Result<()> {
        // Only the reserved invocation can claim the exact original failed
        // row. Re-dispatch by that same invocation uses its saved state.
        db.execute(
            "UPDATE mail_ingestion_v1 SET owner=?4, status='research', research_error=NULL
             WHERE source=?1 AND fingerprint=?2 AND status='failed' AND plan IS NULL AND research_error=?5
             AND owner=(SELECT r.original_owner FROM mail_ingestion_recovery_v1 r
               JOIN checkpoints c ON c.run=r.original_run AND c.revision=r.original_revision
               WHERE r.source=?1 AND r.fingerprint=?2 AND r.run=?3 AND r.settled=0)
             AND (SELECT count(*) FROM mail_ingestion_attempt_v1 WHERE source=?1) < ?6",
            params![source, fingerprint, invocation.run.0, owner, REASON, MAX_PROCESS_ATTEMPTS],
        )?;
        Ok(())
    }

    fn settle(&self, source: &str, run: &RunId, original: &RunId, revision: i64) -> Result<()> {
        let db = self.db.lock().expect("mail ingestion db");
        if db.execute(
            "UPDATE mail_ingestion_recovery_v1 SET settled=1 WHERE source=?1 AND run=?2
             AND original_run=?3 AND original_revision=?4 AND settled=0
             AND EXISTS (SELECT 1 FROM checkpoints c WHERE c.run=?3 AND c.revision=?4)
             AND EXISTS (SELECT 1 FROM mail_ingestion_v1 i WHERE i.source=?1
               AND i.fingerprint=mail_ingestion_recovery_v1.fingerprint
               AND i.status='applied' AND i.plan IS NOT NULL AND json_extract(i.owner,'$.run')=?2)",
            params![source, run.0, original.0, revision],
        )? != 1
        {
            return Err("mail retry has no verified applied plan".into());
        }
        Ok(())
    }
}
