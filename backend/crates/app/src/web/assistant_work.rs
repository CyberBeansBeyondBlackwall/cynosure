use axum::{
    Json,
    extract::{Path, Query, rejection::QueryRejection},
};
use chrono::{DateTime, Days, Utc};
use cynosure_contract::chat::{ChatBody, ChatLink, MessageId};
use serde::Deserialize;

use crate::assistant_work::{self, AssistantWork, WorkConversation};

use super::{MockUser, SelectedUser, WebError, WebResult, blocking};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorkQuery {
    morning: Option<MessageId>,
}

pub(super) async fn report(
    SelectedUser(user): SelectedUser,
    query: Result<Query<WorkQuery>, QueryRejection>,
) -> WebResult<Json<AssistantWork>> {
    let Query(query) = query?;
    build_report(&user, query.morning, user.host.clock.now_ms())
        .await
        .map(Json)
}

pub(super) async fn build_report(
    user: &MockUser,
    morning: Option<MessageId>,
    at: i64,
) -> WebResult<AssistantWork> {
    let now = DateTime::<Utc>::from_timestamp_millis(at)
        .ok_or_else(|| WebError::internal("invalid clock"))?;
    let mut folded = vec![];
    let (zone, date, through) = if let Some(id) = morning {
        let host = user.host.clone();
        let message = blocking(move || {
            host.chat
                .get(ChatLink {
                    message: id,
                    page: None,
                })
                .map_err(WebError::internal)
        })
        .await?
        .ok_or_else(WebError::missing)?;
        let ChatBody::Morning {
            date,
            time_zone,
            summary,
            ..
        } = message.body
        else {
            return Err(WebError::missing());
        };
        folded = summary.map(|s| s.folded).unwrap_or_default();
        let through =
            DateTime::from_timestamp_millis(message.at_ms.parse().map_err(WebError::internal)?)
                .ok_or_else(|| WebError::internal("invalid morning time"))?;
        (
            time_zone.parse().map_err(WebError::internal)?,
            date.parse().map_err(WebError::internal)?,
            through.min(now),
        )
    } else {
        let zone = user.time_zone.parse().map_err(WebError::internal)?;
        (zone, now.with_timezone(&zone).date_naive(), now)
    };
    // Keep the previous local day in scope for overnight work. The upper
    // bound for a saved morning is fixed, unlike a fresh command.
    let after = date
        .checked_sub_days(Days::new(1))
        .and_then(|day| day.and_hms_opt(0, 0, 0))
        .and_then(|at| at.and_local_timezone(zone).earliest())
        .map(|at| at.to_utc());
    let mut report = assistant_work::report(&user.host, zone, date, after, through)
        .await
        .map_err(WebError::internal)?;
    report.fold(&folded);
    Ok(report)
}

pub(super) async fn saved_report(
    SelectedUser(user): SelectedUser,
    Path(message): Path<MessageId>,
) -> WebResult<Json<AssistantWork>> {
    blocking(move || {
        let mut report = user
            .host
            .chat
            .assistant_work(message)
            .map_err(WebError::internal)?
            .ok_or_else(WebError::missing)?;
        report
            .resolve_legacy_people(&user.host.memory.reader())
            .map_err(WebError::internal)?;
        Ok(Json(report))
    })
    .await
}

pub(super) async fn conversation(
    SelectedUser(user): SelectedUser,
    Path(source): Path<String>,
) -> WebResult<Json<WorkConversation>> {
    blocking(move || {
        assistant_work::source_mail(&user.host, &source)
            .map_err(WebError::internal)?
            .map(|mail| {
                Json(WorkConversation {
                    sender: mail.from_name,
                    received: mail.received,
                    body: mail.body,
                })
            })
            .ok_or_else(WebError::missing)
    })
    .await
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use cynosure_contract::{
        chat::{ChatBody, plain},
        slot::{Slot, SlotChange},
        types::Value,
    };

    use super::*;
    use crate::{
        DemoClock, NoModel, Result, UserHost, UserStorage,
        assistant_work::{
            WorkEvidence, WorkPerson,
            receipts::{CompletedEffect, RuleProvenance, record_completed_effect},
        },
    };

    #[tokio::test]
    async fn legacy_people_resolve_in_live_and_saved_reports() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let at: DateTime<Utc> = "2026-12-10T05:00:00Z".parse()?;
        let storage = UserStorage::new(dir.path().join("state.db"), Arc::new(DemoClock::System))?;
        let host = UserHost::open(&storage, Arc::new(NoModel), |_| Ok(()))?;
        let person = host.memory.reserve_entity("synthetic", "sender")?;
        let known_source = "demo:inbox.csv:known";
        let unknown_source = "demo:inbox.csv:unknown";
        for source in [known_source, unknown_source] {
            host.memory.put_source(
                source,
                r#"{"subject":"Test update","from_name":"Test Person","received":"2026-12-10T05:00:00Z","body":"Update"}"#,
            )?;
        }
        host.memory.apply_trusted_slot(
            known_source,
            SlotChange::Set {
                entity: person.clone(),
                name: "mailbox".try_into()?,
                slot: Slot {
                    type_id: "ProfileMailbox".into(),
                    value: Value::Record(
                        [("email".into(), Value::Text("sender@example.invalid".into()))].into(),
                    ),
                },
            },
        )?;
        let known = WorkPerson {
            id: Some("sender@EXAMPLE.INVALID".into()),
            name: "Test Person".into(),
        };
        let unknown = WorkPerson {
            id: Some("other@example.invalid".into()),
            name: known.name.clone(),
        };
        for (id, evidence) in [
            (
                "known",
                WorkEvidence::Mail {
                    person: known.clone(),
                    source: known_source.into(),
                },
            ),
            (
                "unknown",
                WorkEvidence::Mail {
                    person: unknown.clone(),
                    source: unknown_source.into(),
                },
            ),
            (
                "status",
                WorkEvidence::Status {
                    person: known.clone(),
                },
            ),
        ] {
            record_completed_effect(
                &host,
                &CompletedEffect {
                    id: id.into(),
                    completed_at_ms: at.timestamp_millis(),
                    action: plain("Recorded an update"),
                    reason: plain("Synthetic source"),
                    rule: RuleProvenance {
                        id: "test".into(),
                        revision: "1".into(),
                        label: "Test".into(),
                    },
                    evidence: Some(evidence),
                },
            )
            .await?;
        }
        let zone = chrono_tz::UTC;
        let mut work = assistant_work::report(
            &host,
            zone,
            at.date_naive(),
            Some(at - chrono::Duration::seconds(1)),
            at,
        )
        .await?;
        work.fold(&["known".into()]);
        let resolved = WorkPerson {
            id: Some(person.0),
            name: known.name.clone(),
        };
        let unlinked = WorkPerson {
            id: None,
            name: unknown.name.clone(),
        };
        let assert_people = |work: &AssistantWork| {
            assert_eq!(work.folded[0].mail.as_ref().unwrap().person, resolved);
            assert_eq!(work.mail[0].mail.as_ref().unwrap().person, unlinked);
            assert_eq!(work.statuses[0].person, resolved);
        };
        assert_people(&work);

        work.folded[0].mail.as_mut().unwrap().person = known.clone();
        work.statuses[0].person = known;
        work.mail[0].mail.as_mut().unwrap().person = unknown.clone();
        host.chat
            .send_assistant_work(at.timestamp_millis(), "/работа".into(), work, None)?;
        let message = host
            .chat
            .history(None, 10)?
            .messages
            .into_iter()
            .find(|message| matches!(message.body, ChatBody::Service { .. }))
            .expect("report reply was saved");
        let user = SelectedUser(MockUser::new("synthetic".into(), host.clone()));
        let Json(saved) = saved_report(user, Path(message.id)).await.unwrap();
        assert_people(&saved);
        let stored = host.chat.assistant_work(message.id)?.unwrap();
        assert_eq!(stored.mail[0].mail.as_ref().unwrap().person, unknown);
        Ok(())
    }
}
