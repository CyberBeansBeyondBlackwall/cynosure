//! A repeat is evidence on an existing decision, not another executor input.
use std::collections::HashSet;

use chrono::{DateTime, Utc};
use cynosure_contract::{
    approval::ApprovalRequest,
    channel::{Direction, InvocationRef, Payload, RunId, StreamKey},
    chat::DecisionRepeats,
    journal::Journal,
    types::{Bindings, Value},
};
use cynosure_flow_executor::{Error as FlowError, Status};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::UserHost;
use crate::{Result, chat::Authority, mail, triage, web_ask};

/// Keep this value on the trusted side of the tool boundary. The tool sees
/// only `id()` and evidence; resolve its choice against the listed snapshots.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailDecisionRef {
    scope: String,
    pub(crate) authority: Authority,
    pub(crate) revision: i64,
}

impl MailDecisionRef {
    pub fn invocation(&self) -> &InvocationRef {
        match &self.authority {
            Authority::Approval(invocation) | Authority::Ask { invocation, .. } => invocation,
            Authority::Structure { .. } => unreachable!("mail authority"),
        }
    }

    pub fn id(&self) -> String {
        let key = serde_json::to_vec(&(&self.scope, &self.authority, self.revision))
            .expect("serializable mail decision reference");
        format!("mail-decision:{:x}", Sha256::digest(key))
    }
}

#[derive(Clone, Debug)]
pub struct MailDecisionEvidence {
    pub exact_ref: MailDecisionRef,
    pub original: MailDecisionOrigin,
    /// The typed, frozen request, not text scraped from its presentation.
    pub request: ApprovalRequest,
    pub repeats: Option<DecisionRepeats>,
}

#[derive(Clone, Debug)]
pub struct MailDecisionOrigin {
    pub letter_source: String,
    pub original_received_at: i64,
    pub sender: String,
    /// The display name the letter carries; may be empty.
    pub sender_name: String,
    pub subject: String,
    /// Bounded excerpt of the actual inbound mail, not a matching rule.
    pub body_excerpt: String,
}

impl MailDecisionOrigin {
    /// Who asked, for display: the letter's name, else its address.
    pub fn requester(&self) -> Option<&str> {
        [self.sender_name.as_str(), self.sender.as_str()]
            .into_iter()
            .find(|s| !s.trim().is_empty())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachMailRepeat {
    Attached,
    /// A retry of the same committed membership, including after it closed.
    AlreadyAttached,
    /// The snapshot no longer represents an outstanding authority. Refresh
    /// and reason again; no membership or card was created.
    Stale,
    /// The original is not a repeat of itself.
    Original,
    /// A source can only be attached once, to one exact authority.
    SourceConflict,
}

impl UserHost {
    /// List at most 64 outstanding authorities in stable run order, including
    /// authorities not yet published in chat. Chat pages never determine liveness.
    pub async fn list_mail_decisions(&self, limit: usize) -> Result<Vec<MailDecisionEvidence>> {
        self.list_mail_decisions_before(limit, u64::MAX, i64::MAX)
            .await
    }

    pub(crate) async fn list_mail_decisions_before(
        &self,
        limit: usize,
        sequence_cutoff: u64,
        receipt_cutoff: i64,
    ) -> Result<Vec<MailDecisionEvidence>> {
        let limit = limit.min(64);
        let mut found = Vec::new();
        if limit == 0 {
            return Ok(found);
        }
        let scope = self.chat.mail_decision_scope()?;
        for (run, sequence) in self.mail_decision_runs()? {
            if sequence < sequence_cutoff
                && let Some(evidence) = self.mail_decision(&scope, &run, sequence).await?
                && evidence.original.original_received_at <= receipt_cutoff
            {
                found.push(evidence);
                if found.len() == limit {
                    break;
                }
            }
        }
        Ok(found)
    }

    /// Count letters attached to live decisions, including distinct repeats
    /// received during the interval even when the original request is older.
    pub(crate) async fn mail_awaiting_decision_count(
        &self,
        after: DateTime<Utc>,
        through: DateTime<Utc>,
    ) -> Result<usize> {
        let after = after.timestamp_millis();
        let through = through.timestamp_millis();
        let scope = self.chat.mail_decision_scope()?;
        let mut sources = HashSet::new();
        for (run, sequence) in self.mail_decision_runs()? {
            let Some(evidence) = self.mail_decision(&scope, &run, sequence).await? else {
                continue;
            };
            let original = evidence.original;
            if after < original.original_received_at && original.original_received_at <= through {
                sources.insert(original.letter_source);
            }
            for (source, received) in self.chat.repeat_sources(&evidence.exact_ref.authority)? {
                if after < received && received <= through {
                    sources.insert(source);
                }
            }
        }
        Ok(sources.len())
    }

    fn mail_decision_runs(&self) -> Result<Vec<(RunId, u64)>> {
        let mut runs = self.chat.mail_runs(&self.mail_run_prefix)?;
        if let Some((_, run, sequence)) = self.chat.settled_retry()? {
            runs.push((run, sequence));
            runs.sort_unstable_by(|(a, _), (b, _)| a.0.cmp(&b.0));
        }
        Ok(runs)
    }

    /// Attach an already-chosen repeat by durable transport/source identity and
    /// its original receipt time in UTC milliseconds. This performs no match,
    /// approval, invocation, or publication of a new card.
    pub async fn attach_mail_repeat(
        &self,
        letter_source: &str,
        original_received_at: i64,
        exact_ref: &MailDecisionRef,
    ) -> Result<AttachMailRepeat> {
        if letter_source.trim().is_empty() {
            return Err("empty repeat source".into());
        }
        let _guard = self.chat_sync.lock().await;
        let scope = self.chat.mail_decision_scope()?;
        if exact_ref.scope != scope {
            return Ok(AttachMailRepeat::Stale);
        }
        if let Some(outcome) = self.chat.mail_repeat_replay(letter_source, exact_ref)? {
            return Ok(outcome);
        }
        let run = &exact_ref.invocation().run;
        let Some(sequence) = self.mail_inbound_sequence(run)? else {
            return Ok(AttachMailRepeat::Stale);
        };
        let Some(evidence) = self
            .mail_decision(&scope, run, sequence)
            .await?
            .filter(|e| e.exact_ref == *exact_ref)
        else {
            return Ok(AttachMailRepeat::Stale);
        };
        if letter_source == evidence.original.letter_source {
            return Ok(AttachMailRepeat::Original);
        }
        self.chat.record_wait(
            &exact_ref.authority,
            evidence.original.requester(),
            evidence.original.original_received_at,
        )?;
        self.chat
            .attach_mail_repeat(letter_source, original_received_at, exact_ref)
    }

    async fn mail_decision(
        &self,
        scope: &str,
        run: &RunId,
        sequence: u64,
    ) -> Result<Option<MailDecisionEvidence>> {
        // The executor validates its pinned catalog/slots. Read the revision
        // first; the SQLite check after status rejects any intervening change.
        let Some(revision) = self.chat.checkpoint_revision(run)? else {
            return Ok(None);
        };
        let (request, authority) = match self.executor.status(run).await {
            Ok(Status::AwaitingApproval(request)) if request.node.plugin == triage::STUB => {
                let authority = Authority::Approval(request.invocation.clone());
                (request, authority)
            }
            Ok(Status::AwaitingReply { request })
                if request.node == web_ask::registration().key =>
            {
                let Some(sequence) = self.chat.mail_ask_sequence(&request.invocation)? else {
                    return Ok(None);
                };
                let authority = Authority::Ask {
                    sequence,
                    invocation: request.invocation.clone(),
                };
                (request, authority)
            }
            Ok(_) | Err(FlowError::MissingRun | FlowError::CatalogChanged) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let exact_ref = MailDecisionRef {
            scope: scope.into(),
            authority,
            revision,
        };
        let Some(original) = self.mail_origin(sequence).await? else {
            return Ok(None);
        };
        let Some(repeats) = self.chat.live_mail_metadata(&exact_ref)? else {
            return Ok(None);
        };
        Ok(Some(MailDecisionEvidence {
            exact_ref,
            original,
            request,
            repeats,
        }))
    }

    pub(crate) async fn mail_card(
        &self,
        invocation: &InvocationRef,
    ) -> Result<Option<triage::mail_card::MailCard>> {
        let Some(ingestion) = &self.ingestion else {
            return Ok(None);
        };
        let Some(sequence) = self.mail_inbound_sequence(&invocation.run)? else {
            return Ok(None);
        };
        let Some(original) = self.mail_origin(sequence).await? else {
            return Ok(None);
        };
        ingestion.card(&original.letter_source)
    }

    pub(crate) fn mail_inbound_sequence(&self, run: &RunId) -> Result<Option<u64>> {
        Ok(match self.chat.mail_sequence(&self.mail_run_prefix, run)? {
            Some(sequence) => Some(sequence),
            None => self
                .chat
                .settled_retry()?
                .and_then(|(_, retry, sequence)| (&retry == run).then_some(sequence)),
        })
    }

    async fn mail_origin(&self, sequence: u64) -> Result<Option<MailDecisionOrigin>> {
        let stream = StreamKey {
            plugin: mail::PLUGIN.into(),
            direction: Direction::Inbound,
        };
        let Some(envelope) = self
            .journal
            .read_after(stream, sequence - 1, 1)
            .await?
            .pop()
            .filter(|e| e.sequence == sequence)
        else {
            return Ok(None);
        };
        match envelope.payload {
            Payload::Event {
                event,
                run: None,
                value: Value::Record(fields),
            } if event == mail::RECEIVED => Ok(Some(origin(&fields)?)),
            _ => Ok(None),
        }
    }
}

fn origin(fields: &Bindings) -> Result<MailDecisionOrigin> {
    let text = |key| match fields.get(key) {
        Some(Value::Text(s)) => Ok(s.as_str()),
        _ => Err("missing mail evidence field"),
    };
    let Some(Value::Time(at)) = fields.get("received") else {
        return Err("missing mail receive time".into());
    };
    Ok(MailDecisionOrigin {
        letter_source: text("source")?.into(),
        original_received_at: DateTime::parse_from_rfc3339(at)?.timestamp_millis(),
        sender: text("from_email")?.into(),
        sender_name: text("from_name").unwrap_or_default().trim().into(),
        subject: text("subject")?.into(),
        body_excerpt: text("body")?.chars().take(1600).collect(),
    })
}

#[cfg(test)]
mod tests;
