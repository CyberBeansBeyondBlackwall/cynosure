use cynosure_contract::{channel::InvocationRef, chat::plain, types::EntityId};
use cynosure_memory_store::MemoryReader;
use serde::{Deserialize, Serialize};

use super::{Action, Candidate, Followup, REMINDER, text};
use crate::{
    Result, UserHost,
    assistant_work::{WorkEvidence, WorkPerson},
    automation::{AutomationCase, AutomationMode},
    morning_digest::{self, CompletedEffect, RuleProvenance},
};

#[derive(Serialize, Deserialize)]
struct Pending {
    id: String,
    invocation: InvocationRef,
    entity: EntityId,
    action: String,
    rule: RuleProvenance,
    #[serde(default)]
    evidence: Option<WorkEvidence>,
}

impl Followup {
    pub(super) async fn auto_remind(
        &self,
        inv: InvocationRef,
        candidate: &Candidate,
        draft: String,
        revision: String,
    ) -> Result<()> {
        let pending = Pending {
            id: format!("assignment-reminder:{}:{}", inv.run.0, inv.invocation.0),
            invocation: inv.clone(),
            entity: candidate.entity.clone(),
            action: format!("Локальное напоминание записано: «{}»", candidate.title),
            evidence: candidate.evidence.as_ref().map(|e| WorkEvidence::Mail {
                person: WorkPerson {
                    id: Some(candidate.owner.0.clone()),
                    name: candidate.owner_name.clone(),
                },
                source: e.source.clone(),
            }),

            rule: RuleProvenance {
                id: AutomationCase::ID.into(),
                revision,
                label: AutomationCase::LABEL.into(),
            },
        };
        let pinned: Pending = serde_json::from_str(
            &self
                .automation
                .stage_automation(&pending.id, &serde_json::to_string(&pending)?)?,
        )?;
        if self
            .commit_with_rule(inv, candidate, Action::Reminder(draft), Some(&pinned.rule))
            .await?
            == text("stale: no effect")
        {
            self.automation.finish_automation(&pinned.id)?;
        }
        Ok(())
    }

    pub(super) fn auto_revision(&self) -> Result<Option<String>> {
        Ok(self
            .automation
            .automation_rule()?
            .filter(|rule| rule.mode == AutomationMode::Auto)
            .map(|rule| rule.revision))
    }
}

fn recorded(reader: &MemoryReader, pending: &Pending) -> Result<Option<i64>> {
    let mut after = 0;
    loop {
        let events = reader.slot_history(&pending.entity, after, 128)?;
        if let Some(event) = events.iter().find(|e| {
            e.invocation.as_ref() == Some(&pending.invocation)
                && e.changes
                    .iter()
                    .any(|change| change.name.as_str() == REMINDER)
        }) {
            return Ok(Some(
                chrono::DateTime::parse_from_rfc3339(&event.at)?.timestamp_millis(),
            ));
        }
        if events.len() < 128 {
            return Ok(None);
        }
        after = events.last().unwrap().id;
    }
}

pub(crate) async fn flush(host: &UserHost) -> Result<()> {
    let reader = host.memory.reader();
    for pending in host.chat.pending_automation()? {
        let pending: Pending = serde_json::from_str(&pending)?;
        let Some(completed_at_ms) = recorded(&reader, &pending)? else {
            continue;
        };
        if morning_digest::already_recorded(host, &pending.id).await? {
            host.chat.finish_automation(&pending.id)?;
            continue;
        }
        morning_digest::record_completed_effect(host, &CompletedEffect {
            id: pending.id.clone(), completed_at_ms,
            evidence: pending.evidence,

            action: plain(pending.action), reason: plain("Расхождение срока с письмом. Записано только в локальную историю; письмо не отправлялось."), rule: pending.rule,
        }).await?;
        host.chat.finish_automation(&pending.id)?;
    }
    Ok(())
}
