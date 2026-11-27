use std::collections::HashSet;

use chrono::{DateTime, Utc};
use cynosure_contract::{
    channel::{Direction, Payload, StreamKey},
    chat::ChatText,
    journal::Journal,
    types::Value,
};
use serde::{Deserialize, Serialize};

use crate::{Result, UserHost};

const EVENT: &str = "completed-under-rule-v1";

/// Immutable provenance from the opt-in that authorized the effect, not the
/// user's current preference (which can change before the digest).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleProvenance {
    pub id: String,
    pub revision: String,
    pub label: String,
}

/// Receipt from a trusted executor after successful automatic execution.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletedEffect {
    pub id: String,
    pub completed_at_ms: i64,
    pub action: ChatText,
    pub reason: ChatText,
    pub rule: RuleProvenance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<super::WorkEvidence>,
}

fn stream() -> StreamKey {
    StreamKey {
        plugin: "automation-effects".into(),
        direction: Direction::Inbound,
    }
}

/// Record only after the effect owner has durably verified success under a
/// user's opt-in. Retrying this write must reuse the same namespaced effect ID
/// and receipt. This records a receipt; it neither grants permission nor runs
/// anything. A producer owns recovery (e.g. via its durable effect outbox).
pub async fn record_completed_effect(host: &UserHost, receipt: &CompletedEffect) -> Result<()> {
    if [
        &receipt.id,
        &receipt.rule.id,
        &receipt.rule.revision,
        &receipt.rule.label,
    ]
    .into_iter()
    .any(|field| field.trim().is_empty())
        || receipt.action.is_empty()
        || receipt.reason.is_empty()
    {
        return Err("completed effect requires an ID, action, reason and rule provenance".into());
    }
    host.journal
        .append(
            stream(),
            Payload::Event {
                event: EVENT.into(),
                run: None,
                value: Value::Text(serde_json::to_string(receipt)?),
            },
        )
        .await?;
    Ok(())
}

// The local assignment outbox has one driver. On restart, check whether
// the append already committed before acknowledging the staged receipt.
pub(crate) async fn already_recorded(host: &UserHost, id: &str) -> Result<bool> {
    let mut cursor = 0;
    loop {
        let rows = host.journal.read_after(stream(), cursor, 128).await?;
        if rows.is_empty() {
            return Ok(false);
        }
        for row in rows {
            cursor = row.sequence;
            if let Payload::Event {
                event,
                run: None,
                value: Value::Text(json),
            } = row.payload
                && event == EVENT
                && serde_json::from_str::<CompletedEffect>(&json)?.id == id
            {
                return Ok(true);
            }
        }
    }
}

pub(crate) async fn between(
    journal: &dyn Journal,
    previous: Option<DateTime<Utc>>,
    at: DateTime<Utc>,
) -> Result<Vec<CompletedEffect>> {
    // The first occurrence establishes the baseline. No invented lookback.
    let Some(previous) = previous else {
        return Ok(vec![]);
    };
    let (previous, at) = (previous.timestamp_millis(), at.timestamp_millis());
    let mut seen = HashSet::new();
    let mut rows = vec![];
    let mut cursor = 0;
    loop {
        let batch = journal.read_after(stream(), cursor, 128).await?;
        if batch.is_empty() {
            break;
        }
        for row in batch {
            cursor = row.sequence;
            if let Payload::Event {
                event,
                run: None,
                value: Value::Text(json),
            } = row.payload
                && event == EVENT
            {
                let effect: CompletedEffect = serde_json::from_str(&json)?;
                if seen.insert(effect.id.clone())
                    && previous < effect.completed_at_ms
                    && effect.completed_at_ms <= at
                {
                    rows.push(effect);
                }
            }
        }
    }
    rows.sort_by(|a, b| (a.completed_at_ms, &a.id).cmp(&(b.completed_at_ms, &b.id)));
    Ok(rows)
}
