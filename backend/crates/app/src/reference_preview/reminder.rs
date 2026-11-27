use std::sync::Arc;

use chrono::{DateTime, Datelike, NaiveDateTime, Timelike, Utc};
use chrono_tz::Tz;
use cynosure_contract::{
    ContractFuture,
    clock::Clock,
    think::{Think, ThinkRequest},
    types::Value,
};
use serde::Deserialize;

use crate::{
    NoModel, Result, UserHost,
    assignment_followup::{self, Scope},
    automation::AutomationMode,
};

use super::{ReplayClock, completed, local_time, wait};

/// This is an operator's attestation, not an inferred task/mail association.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OptIn {
    pub(super) at: String,
    task_source: String,
    mail_source: String,
    discrepancy_quote: String,
}

impl OptIn {
    pub(super) fn prepare(self) -> Result<(Scope, Arc<dyn Think>)> {
        let quote = self.discrepancy_quote;
        if !self.task_source.starts_with("demo:tasks.csv:")
            || !self.mail_source.starts_with("demo:inbox.csv:")
            || quote.trim().is_empty()
            || quote.chars().count() > 400
        {
            return Err("local reminder needs explicit task and inbox sources plus an exact discrepancy quote".into());
        }
        Ok((
            Scope {
                only_task_source: Some(self.task_source.clone()),
                evidence: [(self.task_source, self.mail_source)].into(),
            },
            Arc::new(OperatorJudgment(quote)),
        ))
    }
}

struct OperatorJudgment(String);
impl Think for OperatorJudgment {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move {
            // This adapter serves the existing assignment evidence review only.
            // The flow independently verifies that the excerpt occurs in the imported body.
            if !matches!(request.inputs.get("mail_body"), Some(Value::Text(body)) if body.contains(&self.0))
            {
                return Err("operator quote does not occur in the linked imported mail".into());
            }
            Ok(Value::Record(
                [
                    ("kind".into(), Value::Text("discrepancy".into())),
                    ("quote".into(), Value::Text(self.0.clone())),
                ]
                .into(),
            ))
        })
    }
}

pub(super) fn disabled() -> (Scope, Arc<dyn Think>) {
    (Scope::default(), Arc::new(NoModel))
}

pub(super) async fn run(
    host: &UserHost,
    clock: &ReplayClock,
    zone: Tz,
    at: NaiveDateTime,
) -> Result<()> {
    // Provision the existing preference only for the new private DB and only
    // when the operator has explicitly opted in. The flow still owns the write.
    let rule = host
        .chat
        .set_automation(None, AutomationMode::Auto, clock.now_ms())?
        .ok_or("expected a new local automation preference")?;
    let cadence = format!(
        "{} {} {} {} *",
        at.minute(),
        at.hour(),
        at.day(),
        at.month()
    );
    let schedule = assignment_followup::create_schedule(host, cadence).await?;
    wait(
        host,
        async || Ok(completed(host, &schedule).await?.then_some(())),
        "assignment schedule was not created",
    )
    .await?;
    let at = local_time(zone, at)?;
    clock.set(at);
    let lower = DateTime::<Utc>::from_timestamp_millis(at - 1).ok_or("invalid reminder time")?;
    let upper = DateTime::<Utc>::from_timestamp_millis(at).ok_or("invalid reminder time")?;
    // The next digest does not collect receipts until drive_once flushes the
    // assignment outbox; the post-publication check requires a linked receipt.
    wait(
        host,
        async || {
            let effects =
                crate::morning_digest::completed_between(host.journal.as_ref(), Some(lower), upper)
                    .await?;
            Ok(effects
                .iter()
                .any(|effect| {
                    effect.rule.id == crate::automation::AutomationCase::ID
                        && effect.rule.revision == rule.revision
                })
                .then_some(()))
        },
        "opted-in assignment did not record a local reminder",
    )
    .await?;
    Ok(())
}
