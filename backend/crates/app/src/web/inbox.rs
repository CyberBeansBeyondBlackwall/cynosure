use std::time::Duration;

use axum::{
    Json,
    extract::{
        Query,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode},
    response::{
        Sse,
        sse::{Event, KeepAlive},
    },
};
use cynosure_contract::{
    approval::ApprovalRequest,
    channel::RunId,
    types::{EntityId, Value},
};
use cynosure_flow_executor::{ApprovalOutcome, Error as FlowError, Status};
use cynosure_memory_store::{
    ChoiceKind, CurationChoice, Error as MemoryError, MemoryReader, QuestionKind,
};
use serde::Deserialize;

use super::{MockUser, SelectedUser, WebError, WebResult, blocking, event_after, page, page_limit};
use crate::{UserHost, api, triage, web_ask};

#[derive(Deserialize)]
pub(super) struct InboxQuery {
    after: Option<String>,
    limit: Option<u32>,
}

pub(super) async fn get_inbox(
    SelectedUser(user): SelectedUser,
    query: Result<Query<InboxQuery>, QueryRejection>,
) -> WebResult<Json<api::Inbox>> {
    let Query(q) = query?;
    Ok(Json(
        snapshot(
            &user.host,
            event_after(q.after.as_deref())?,
            page_limit(q.limit)?,
        )
        .await?,
    ))
}

async fn snapshot(host: &UserHost, after: i64, limit: u32) -> WebResult<api::Inbox> {
    let reader = host.memory.reader();
    let questions = blocking(move || {
        reader
            .open_questions(after, limit + 1)
            .map_err(WebError::internal)
    })
    .await?;
    let (questions, next_question_after) = page(questions, limit, |q| q.event.to_string());
    let questions = questions.into_iter().map(question_dto).collect();
    let morning_digest = crate::morning_digest::latest(host)
        .await
        .map_err(WebError::internal)?;
    let digest_questions = if morning_digest.is_some() {
        let reader = host.memory.reader();
        blocking(move || {
            Ok(reader
                .open_questions(0, 3)
                .map_err(WebError::internal)?
                .into_iter()
                .map(question_dto)
                .collect())
        })
        .await?
    } else {
        vec![]
    };
    let mut approvals = Vec::new();
    for run in host.executor.runs().await.map_err(WebError::internal)? {
        match host.executor.status(&run).await {
            Ok(Status::AwaitingApproval(request)) => approvals.push(present_approval(request)?),
            Ok(_) | Err(FlowError::CatalogChanged) => (),
            Err(err) => return Err(WebError::internal(err)),
        }
    }
    approvals.sort_unstable_by(|a, b| a.run.cmp(&b.run));
    Ok(api::Inbox {
        morning_digest,
        digest_questions,
        approvals,
        asks: web_ask::pending(host).await.map_err(WebError::internal)?,
        questions,
        next_question_after,
    })
}

fn question_dto(q: cynosure_memory_store::OpenQuestion) -> api::Question {
    api::Question {
        id: q.id.0,
        event: q.event.to_string(),
        evidence: q.evidence,
        question: match q.kind {
            QuestionKind::PhantomTag { label } => api::QuestionKind::PhantomTag { label },
            QuestionKind::UncertainMatch { from, into } => api::QuestionKind::UncertainMatch {
                from: from.0,
                into: into.0,
            },
        },
        choices: q.choices.iter().map(choice_dto).collect(),
    }
}

pub(crate) fn present_approval(request: ApprovalRequest) -> WebResult<api::Approval> {
    let text = |key| match request.inputs.get(key) {
        Some(Value::Text(value)) => Some(value.clone()),
        _ => None,
    };
    let (title, reason, recipient, subject, text) = if crate::host::is_local_notice(&request.node) {
        (
            "Опубликовать уведомление в чате",
            if request.node.name == crate::host::TIMED_NOTICE {
                "Только локальная публикация в чате, без внешней отправки."
            } else {
                "Этот поток требует подтверждения перед публикацией уведомления в чате."
            },
            None,
            None,
            text("message"),
        )
    } else if request.node == crate::meeting_protocol::join_node() {
        let at = |key| match request.inputs.get(key) {
            Some(Value::Time(value)) => Some(value.as_str()),
            _ => None,
        };
        (
            "Подключить бота к встрече",
            "Бот войдёт в звонок в назначенное время и запишет звук для протокола.",
            None,
            text("title"),
            text("link")
                .zip(at("start").zip(at("end")))
                .map(|(link, (start, end))| format!("{start} — {end}\n{link}")),
        )
    } else if request.node == crate::meeting_protocol::mail_node() {
        (
            "Симулировать рассылку протокола",
            "Это отдельное подтверждение. Реальное письмо не отправляется.",
            Some(crate::meeting_protocol::DESTINATION.into()),
            Some("Протокол встречи".into()),
            text("message"),
        )
    } else if request.node.plugin == triage::STUB {
        let title = match request.node.name.as_str() {
            "reply" => "Ответить на письмо",
            "forward" => "Переслать письмо",
            "delegate" => "Делегировать письмо",
            "review" => "Отметить письмо для ручной проверки",
            _ => return Err(WebError::internal("missing approval presentation")),
        };
        (
            title,
            "Политика почты требует вашего подтверждения этого действия.",
            text("to").filter(|to| !to.is_empty()),
            text("subject"),
            text("message"),
        )
    } else {
        return Err(WebError::internal("missing approval presentation"));
    };
    Ok(api::Approval {
        run: request.invocation.run.0,
        invocation: request.invocation.invocation.0,
        title: title.into(),
        reason: reason.into(),
        recipient,
        subject,
        text: text.ok_or_else(|| WebError::internal("missing approval text"))?,
    })
}

pub(super) async fn events(
    SelectedUser(user): SelectedUser,
    headers: HeaderMap,
) -> WebResult<Sse<impl futures_util::Stream<Item = Result<Event, WebError>>>> {
    let mut cursor = match headers.get("last-event-id") {
        None => 0,
        Some(id) => id
            .to_str()
            .ok()
            .and_then(|s| s.parse::<i64>().ok())
            .and_then(|id| u64::try_from(id).ok())
            .ok_or_else(WebError::bad_request)?,
    };
    let initial = snapshot(&user.host, 0, 50).await?;
    let stream = async_stream::try_stream! {
        yield Event::default().event("inbox").json_data(&initial).map_err(WebError::internal)?;
        let mut last = initial;
        let mut tick = tokio::time::interval(Duration::from_millis(300));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let inbox = snapshot(&user.host, 0, 50).await?;
            if inbox != last {
                yield Event::default().event("inbox").json_data(&inbox).map_err(WebError::internal)?;
                last = inbox;
            }
            for command in user.host.web.read_after(cursor, 128).await.map_err(WebError::internal)? {
                cursor = command.sequence();
                if command.node() != "notify" { continue; }
                let Some(Value::Text(message)) = command.inputs().get("message") else { Err(WebError::internal("invalid web command"))?; unreachable!() };
                let notification = api::Notification {
                    sequence: cursor.to_string(), run: command.invocation().run.0.clone(),
                    invocation: command.invocation().invocation.0.clone(), message: message.clone(),
                };
                yield Event::default().event("notification").id(&notification.sequence).json_data(&notification).map_err(WebError::internal)?;
            }
        }
    };
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

pub(super) async fn decide(
    SelectedUser(user): SelectedUser,
    body: Result<Json<api::Decision>, JsonRejection>,
) -> WebResult<StatusCode> {
    let Json(decision) = body?;
    tokio::spawn(async move {
        let host = user.host.clone();
        let _guard = host.chat_sync.lock().await;
        crate::chat::reconcile(&host)
            .await
            .map_err(WebError::internal)?;
        apply(user, decision).await?;
        crate::chat::reconcile(&host)
            .await
            .map_err(WebError::internal)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(WebError::internal)?
}

pub(crate) async fn apply(user: MockUser, decision: api::Decision) -> WebResult<()> {
    match decision {
        api::Decision::Approval {
            run,
            invocation,
            verdict,
        } => {
            let request = match user.host.executor.status(&RunId(run)).await {
                Ok(Status::AwaitingApproval(request))
                    if request.invocation.invocation.0 == invocation =>
                {
                    request
                }
                Ok(_) | Err(FlowError::MissingRun | FlowError::CatalogChanged) => {
                    return Err(WebError::stale());
                }
                Err(err) => return Err(WebError::internal(err)),
            };
            let now = user.host.clock.now_ms();
            let due = decision_due(now, response_deadline(&request));
            approval_result(
                user.host
                    .approvals
                    .grace(
                        &request,
                        now,
                        due,
                        matches!(verdict, api::Verdict::Approved),
                    )
                    .await,
            )?;
        }
        api::Decision::Ask { token, decision } => {
            let sequence = token
                .parse::<u64>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(WebError::bad_request)?;
            if let api::AskDecision::Comment { text } = &decision
                && (text.trim().is_empty() || text.len() > 16 * 1024)
            {
                return Err(WebError::bad_request());
            }
            if !web_ask::decide(user.host, sequence, decision)
                .await
                .map_err(WebError::internal)?
            {
                return Err(WebError::stale());
            }
        }
        api::Decision::Structure { event, key, target } => {
            let event = required_event(&event)?;
            blocking(move || decide_structure(user, event, &key, target.as_deref())).await?;
        }
    }
    Ok(())
}

fn required_event(event: &str) -> WebResult<i64> {
    let event = event_after(Some(event))?;
    if event == 0 {
        Err(WebError::bad_request())
    } else {
        Ok(event)
    }
}

fn choices(reader: &MemoryReader, event: i64) -> WebResult<[CurationChoice; 2]> {
    reader
        .open_questions(event - 1, 1)
        .map_err(WebError::internal)?
        .pop()
        .filter(|q| q.event == event)
        .map(|q| q.choices)
        .ok_or_else(WebError::stale)
}

fn choice_dto(choice: &CurationChoice) -> api::Choice {
    let action = match choice.kind() {
        ChoiceKind::ApproveTag => api::ChoiceAction::ApproveTag,
        ChoiceKind::RejectTag => api::ChoiceAction::RejectTag,
        ChoiceKind::MergeSynonym => api::ChoiceAction::MergeSynonym,
        ChoiceKind::ConfirmMatch => api::ChoiceAction::ConfirmMatch,
        ChoiceKind::KeepSeparate => api::ChoiceAction::KeepSeparate,
    };
    api::Choice {
        key: choice.presentation_key(),
        action,
        endpoints: choice.endpoints().map(|(a, b)| (a.0.clone(), b.0.clone())),
    }
}

fn decide_structure(user: MockUser, event: i64, key: &str, target: Option<&str>) -> WebResult<()> {
    let store = &user.host.memory;
    let reader = store.reader();
    let choices = choices(&reader, event)?;
    let choice = if let Some(target) = target {
        let phantom = choices
            .iter()
            .find(|c| c.kind() == ChoiceKind::ApproveTag)
            .ok_or_else(WebError::stale)?;
        reader
            .synonym_choice(phantom, &EntityId(target.into()))
            .map_err(curation_error)?
    } else {
        choices
            .into_iter()
            .find(|c| c.presentation_key() == key)
            .ok_or_else(WebError::stale)?
    };
    if choice.presentation_key() != key {
        return Err(WebError::stale());
    }
    let source = format!("web-decision/{}", uuid::Uuid::new_v4());
    let evidence = serde_json::json!({"user":user.id, "question":choice.question(), "choice":choice_dto(&choice)});
    store
        .put_source(&source, &evidence.to_string())
        .map_err(WebError::internal)?;
    store
        .curator()
        .and_then(|curator| curator.decide(&source, &choice))
        .map_err(curation_error)?;
    Ok(())
}

pub(super) async fn preview(
    SelectedUser(user): SelectedUser,
    body: Result<Json<api::SynonymPreview>, JsonRejection>,
) -> WebResult<Json<api::Choice>> {
    let Json(preview) = body?;
    let event = required_event(&preview.event)?;
    blocking(move || {
        let reader = user.host.memory.reader();
        let choices = choices(&reader, event)?;
        let phantom = choices
            .iter()
            .find(|c| c.kind() == ChoiceKind::ApproveTag && c.presentation_key() == preview.key)
            .ok_or_else(WebError::stale)?;
        let choice = reader
            .synonym_choice(phantom, &EntityId(preview.target))
            .map_err(curation_error)?;
        Ok(Json(choice_dto(&choice)))
    })
    .await
}

pub(super) fn curation_error(err: MemoryError) -> WebError {
    match err {
        MemoryError::Invalid(_) => WebError::stale(),
        err => WebError::internal(err),
    }
}

pub(crate) fn response_deadline(request: &ApprovalRequest) -> Option<i64> {
    // A capability that supplies a typed respond_by input defines the
    // deadline. Do not infer it from the body, subject, or task due date.
    match request.inputs.get("respond_by") {
        Some(Value::Time(at)) => chrono::DateTime::parse_from_rfc3339(at)
            .ok()
            .map(|at| at.timestamp_millis()),
        _ => None,
    }
}

fn decision_due(now: i64, response_deadline: Option<i64>) -> i64 {
    let demo_delay = now.saturating_add(5 * 60 * 1000);
    response_deadline.map_or(demo_delay, |deadline| demo_delay.min(deadline))
}

pub(super) fn approval_result(result: Result<ApprovalOutcome, FlowError>) -> WebResult<()> {
    match result {
        Ok(ApprovalOutcome::Applied) => Ok(()),
        Ok(ApprovalOutcome::Ignored) | Err(FlowError::Conflict | FlowError::Validation(_)) => {
            Err(WebError::stale())
        }
        Err(err) => Err(WebError::internal(err)),
    }
}

#[cfg(test)]
mod grace_tests {
    use super::decision_due;

    #[test]
    fn clamps_to_response_deadline() {
        assert_eq!(decision_due(10, None), 300_010);
        assert_eq!(decision_due(10, Some(59)), 59);
        assert_eq!(decision_due(10, Some(9)), 9);
        assert_eq!(decision_due(10, Some(400_000)), 300_010);
    }
}
