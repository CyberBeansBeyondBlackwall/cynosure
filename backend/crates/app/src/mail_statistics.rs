use chrono::{DateTime, Duration, Utc};

use crate::{
    Result, UserHost,
    assistant_work::{WorkEvidence, receipts},
    automation::AutomationCase,
};

pub(crate) async fn report(host: &UserHost, through_ms: i64) -> Result<String> {
    let through =
        DateTime::<Utc>::from_timestamp_millis(through_ms).ok_or("invalid mail statistics time")?;
    let after = through
        .checked_sub_signed(Duration::hours(24))
        .ok_or("invalid mail statistics window")?;
    // Confirmed mail effects use completion time. A task reminder can cite
    // a letter as evidence, so its provenance excludes it from this total.
    let automatic = receipts::between(host.journal.as_ref(), Some(after), through)
        .await?
        .into_iter()
        .filter(|effect| {
            effect.rule.id != AutomationCase::ID
                && matches!(
                    effect.evidence,
                    Some(
                        WorkEvidence::Mail { .. }
                            | WorkEvidence::Status { .. }
                            | WorkEvidence::Archive { .. }
                    )
                )
        })
        .count();
    let waiting = host.mail_awaiting_decision_count(after, through).await?;
    let reply = host.open_mail_reply_count(after, through)?;
    Ok(format!(
        "Обработано автоматически: {automatic} · Ждут вашего решения: {waiting} · Ответить самому: {reply}"
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use cynosure_contract::chat::plain;

    use super::*;
    use crate::{
        DemoClock, NoModel, UserStorage,
        assistant_work::{
            WorkPerson,
            receipts::{CompletedEffect, RuleProvenance},
        },
        todo::{Candidate, Selection, TodoStatus, TodoUpdate},
    };

    #[tokio::test]
    async fn report_counts_confirmed_mail_effects_and_open_replies_in_the_window() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let through: DateTime<Utc> = "2026-12-10T05:30:00Z".parse()?;
        let at = through.timestamp_millis();
        let host = UserHost::open(
            &UserStorage::new(
                dir.path().join("report.sqlite"),
                Arc::new(DemoClock::Fixed(at)),
            )?,
            Arc::new(NoModel),
            |_| Ok(()),
        )?;
        let receipt = CompletedEffect {
            id: "archive".into(),
            completed_at_ms: at,
            action: plain("Archived a letter"),
            reason: plain("Newsletter"),
            rule: RuleProvenance {
                id: "mail-archive".into(),
                revision: "accepted".into(),
                label: "Archive".into(),
            },
            evidence: Some(WorkEvidence::Archive {
                category: "Reports".into(),
            }),
        };
        for receipt in [
            receipt.clone(),
            receipt.clone(),
            CompletedEffect {
                id: "old".into(),
                completed_at_ms: at - Duration::hours(24).num_milliseconds(),
                ..receipt.clone()
            },
            CompletedEffect {
                id: "future".into(),
                completed_at_ms: at + 1,
                ..receipt.clone()
            },
            CompletedEffect {
                id: "reminder".into(),
                rule: RuleProvenance {
                    id: AutomationCase::ID.into(),
                    ..receipt.rule.clone()
                },
                evidence: Some(WorkEvidence::Mail {
                    person: WorkPerson {
                        id: "person".into(),
                        name: "Owner".into(),
                    },
                    source: "demo:inbox.csv:answered".into(),
                }),
                ..receipt
            },
        ] {
            receipts::record_completed_effect(&host, &receipt).await?;
        }
        let zone = chrono_tz::Europe::Moscow;
        for (key, received, date) in [
            ("at-start", "2026-12-09 08:30", "2026-12-09"),
            ("at-end", "2026-12-10 08:30", "2026-12-10"),
            ("answered", "2026-12-09 10:30", "2026-12-09"),
        ] {
            let source = format!("demo:inbox.csv:{key}");
            host.memory.put_source(
                &source,
                &serde_json::json!({
                    "received": received,
                    "subject": "Synthetic request",
                    "body": "Please reply.",
                    "from_name": "Synthetic sender",
                    "from_email": "sender@example.invalid",
                })
                .to_string(),
            )?;
            host.admit_todos(
                vec![Candidate {
                    source,
                    why: "Needs the manager's signature in the email".into(),
                    date: date.parse()?,
                    selection: Selection::Reply { person: None },
                }],
                zone,
            )?;
        }
        assert!(host.todo.update(TodoUpdate {
            id: "mail:demo:inbox.csv:answered".into(),
            from: TodoStatus::Open,
            to: TodoStatus::Done,
        })?);
        assert_eq!(
            report(&host, at).await?,
            "Обработано автоматически: 1 · Ждут вашего решения: 0 · Ответить самому: 1"
        );
        Ok(())
    }
}
