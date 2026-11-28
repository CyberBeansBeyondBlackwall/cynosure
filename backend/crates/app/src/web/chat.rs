use std::time::Duration;

use axum::{
    Json,
    extract::{
        Path, Query,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode},
    response::{
        Sse,
        sse::{Event, KeepAlive},
    },
};
use cynosure_contract::{chat::*, types::Value};
use cynosure_flow_executor::{Error as FlowError, Status};
use serde::Deserialize;
use uuid::Uuid;

use super::{SelectedUser, WebError, WebResult, blocking, event_after, inbox, page_limit};
use crate::chat;

#[derive(Deserialize)]
pub(super) struct HistoryQuery {
    before: Option<String>,
    limit: Option<u32>,
}

pub(super) async fn mail_notice(
    SelectedUser(user): SelectedUser,
    Path(sequence): Path<u64>,
) -> WebResult<Json<chat::mail_notice::MailNoticeLetter>> {
    chat::mail_notice::letter(&user.host, sequence)
        .await
        .map_err(WebError::internal)?
        .map(Json)
        .ok_or_else(WebError::missing)
}

pub(super) async fn history(
    SelectedUser(user): SelectedUser,
    query: Result<Query<HistoryQuery>, QueryRejection>,
) -> WebResult<(HeaderMap, Json<ChatHistory>)> {
    let Query(query) = query?;
    let before = query
        .before
        .as_deref()
        .map(|b| event_after(Some(b)))
        .transpose()?;
    let limit = page_limit(query.limit)?;
    blocking(move || {
        user.host
            .chat
            .history(before, limit)
            .map(|history| {
                (
                    {
                        let mut headers = HeaderMap::new();
                        headers.insert("x-cynosure-outbox-scope", user.outbox_scope);
                        headers.insert("x-cynosure-now-ms", user.host.clock.now_ms().into());
                        headers.insert(
                            "x-cynosure-missed-action-grace-ms",
                            user.host.missed_action_grace_ms.into(),
                        );
                        if user.time_zone != "UTC" {
                            headers.insert(
                                "x-cynosure-time-zone",
                                user.time_zone.parse().expect("validated IANA time zone"),
                            );
                        }
                        headers
                    },
                    Json(history),
                )
            })
            .map_err(WebError::internal)
    })
    .await
}

#[derive(Deserialize)]
pub(super) struct LinkQuery {
    page: Option<PageId>,
}

pub(super) async fn message(
    SelectedUser(user): SelectedUser,
    Path(message): Path<MessageId>,
    query: Result<Query<LinkQuery>, QueryRejection>,
) -> WebResult<Json<ChatMessage>> {
    let Query(LinkQuery { page }) = query?;
    blocking(move || {
        user.host
            .chat
            .get(ChatLink { message, page })
            .map_err(WebError::internal)?
            .map(Json)
            .ok_or_else(WebError::missing)
    })
    .await
}

#[derive(Deserialize)]
pub(super) struct EventsQuery {
    after: Option<String>,
}

pub(super) async fn events(
    SelectedUser(user): SelectedUser,
    headers: HeaderMap,
    query: Result<Query<EventsQuery>, QueryRejection>,
) -> WebResult<Sse<impl futures_util::Stream<Item = WebResult<Event>>>> {
    let Query(query) = query?;
    let mut cursor = event_after(
        headers
            .get("last-event-id")
            .map(|id| id.to_str())
            .transpose()
            .map_err(|_| WebError::bad_request())?
            .or(query.after.as_deref()),
    )?;
    let stream = async_stream::try_stream! {
        let mut tick = tokio::time::interval(Duration::from_millis(250));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut previous = None;
        let mut next_clock = tokio::time::Instant::now();
        loop {
            if tokio::time::Instant::now() >= next_clock {
                yield Event::default().event("clock").data(user.host.clock.now_ms().to_string());
                next_clock = tokio::time::Instant::now() + Duration::from_secs(30);
            }
            let activity = if user.host.activity.reply.running() {
                "reply"
            } else if user.host.activity.mail.running() {
                "mail"
            } else if user.host.compose.holds_decisions() {
                "summary"
            } else {
                "idle"
            };
            if previous != Some(activity) {
                previous = Some(activity);
                yield Event::default().event("assistant-activity").data(activity);
            }
            let host = user.host.clone();
            let changes = blocking(move || host.chat.changes(cursor,128).map_err(WebError::internal)).await?;
            if changes.is_empty() { tick.tick().await; }
            for change in changes {
                cursor = change.sequence.parse().map_err(WebError::internal)?;
                yield Event::default().event("chat").id(&change.sequence).json_data(change).map_err(WebError::internal)?;
            }
        }
    };
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

pub(super) async fn send(
    SelectedUser(user): SelectedUser,
    headers: HeaderMap,
    body: Result<Json<ChatSend>, JsonRejection>,
) -> WebResult<(StatusCode, Json<ChatMessage>)> {
    let Json(send) = body?;
    if send.text.trim().is_empty()
        || send.text.len() > 16 * 1024
        || send
            .scenario_revision
            .as_ref()
            .is_some_and(|revision| send.reply_to.is_some() || revision.parse::<i64>().is_err())
    {
        return Err(WebError::bad_request());
    }
    let key = headers
        .get("x-cynosure-send-id")
        .map(|key| {
            if !headers.contains_key("x-cynosure-outbox-scope") {
                return Err(WebError::bad_request());
            }
            key.to_str()
                .ok()
                .and_then(|key| Uuid::parse_str(key).ok())
                .ok_or_else(WebError::bad_request)
        })
        .transpose()?;
    let at = user.host.clock.now_ms();
    if send.reply_to.is_none() && send.scenario_revision.is_none() && send.text.trim() == "/работа"
    {
        let report = super::assistant_work::build_report(&user, None, at).await?;
        return blocking(move || {
            user.host
                .chat
                .send_assistant_work(at, send.text, report, key)
                .map(|message| (StatusCode::CREATED, Json(message)))
                .map_err(WebError::internal)
        })
        .await;
    }
    blocking(move || {
        user.host
            .chat
            .send_with_key(at, send, key, &user.id)
            .map_err(super::workflows::error)?
            .map(|m| (StatusCode::CREATED, Json(m)))
            .ok_or_else(WebError::missing)
    })
    .await
}

pub(super) async fn read(
    SelectedUser(user): SelectedUser,
    Path(id): Path<MessageId>,
) -> WebResult<Json<ChatMessage>> {
    blocking(move || {
        user.host
            .chat
            .read(id)
            .map_err(WebError::internal)?
            .map(Json)
            .ok_or_else(WebError::missing)
    })
    .await
}

#[derive(Deserialize)]
pub(super) struct ActionDelays {
    actions: Vec<ActionDelay>,
}

#[derive(Deserialize)]
struct ActionDelay {
    id: Uuid,
    target: ChatPageRevision,
    reason: DeliveryDelay,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum DeliveryDelay {
    Reach,
    Service,
    Unconfirmed,
}

pub(super) async fn action_delays(
    SelectedUser(user): SelectedUser,
    body: Result<Json<ActionDelays>, JsonRejection>,
) -> WebResult<Json<Option<ChatMessage>>> {
    let Json(report) = body?;
    if report.actions.is_empty() || report.actions.len() > 64 {
        return Err(WebError::bad_request());
    }
    blocking(move || {
        let host = &user.host;
        let mut notices = Vec::new();
        for ActionDelay { id, target, reason } in report.actions {
            if host
                .chat
                .action_receipt(&id.to_string())
                .map_err(WebError::internal)?
                .is_some()
            {
                continue;
            }
            let link = ChatLink {
                message: target.message,
                page: Some(target.page),
            };
            let Some(message) = host.chat.get(link).map_err(WebError::internal)? else {
                continue;
            };
            let Some(page) = message.body.pages().iter().find(|page| {
                page.id == target.page
                    && page.kind == DecisionKind::ExactApproval
                    && page.revision == target.revision
                    && page.state == DecisionState::Pending
            }) else {
                continue;
            };
            notices.push((target, reason.notice(&page.card)));
        }
        host.chat
            .publish_missed_actions(host.clock.now_ms(), &notices)
            .map(Json)
            .map_err(WebError::internal)
    })
    .await
}

impl DeliveryDelay {
    fn notice(self, card: &DecisionCard) -> String {
        let (reason, next) = match self {
            Self::Reach => (
                "не удалось связаться с сервисом",
                "Сделаю, как только он ответит.",
            ),
            Self::Service => (
                "сервис не подтвердил сохранение",
                "Повторю, как только сервис ответит.",
            ),
            Self::Unconfirmed => ("ещё жду ответа сервиса", "Сделаю, как только он ответит."),
        };
        // Only an overdue affirmative answer is reported by the outbox.
        if let Some(action) = &card.yes_not_done {
            return format!("{action}: {reason}. {next}");
        }
        let title = approval_caption(card);
        let mut chars = reason.chars();
        let first = chars.next().expect("delay reason is nonempty");
        format!(
            "Ещё не выполнил решение: «{title}». {}{}. {next}",
            first.to_uppercase(),
            chars.as_str(),
        )
    }
}

pub(super) fn decision_caption(
    store: &crate::chat::ChatStore,
    target: ChatPageRevision,
) -> WebResult<Option<String>> {
    let link = ChatLink {
        message: target.message,
        page: Some(target.page),
    };
    Ok(store
        .get(link)
        .map_err(WebError::internal)?
        .and_then(|message| {
            message
                .body
                .pages()
                .iter()
                .find(|page| page.id == target.page)
                .map(|page| approval_caption(&page.card))
        }))
}

fn approval_caption(card: &DecisionCard) -> String {
    let title: String = card
        .question
        .iter()
        .map(|part| match part {
            TextPart::Text { text } => text.as_str(),
            TextPart::Entity { label, .. } | TextPart::Mail { label, .. } => label.as_str(),
        })
        .collect();
    title.trim().trim_end_matches('?').to_owned()
}

pub(super) async fn decide(
    SelectedUser(user): SelectedUser,
    body: Result<Json<ChatDecision>, JsonRejection>,
) -> WebResult<StatusCode> {
    let Json(mut request) = body?;
    // The HTTP client may disconnect while the underlying authority commits.
    // Keep reconciliation and revision checks serialized in the host task.
    tokio::spawn(async move {
        let host = user.host.clone();
        let _guard = host.chat_sync.lock().await;
        chat::reconcile(&host).await.map_err(WebError::internal)?;
        let target = request.target;
        if host
            .chat
            .is_workflow_page(target.page)
            .map_err(WebError::internal)?
            && let Some(message) = host
                .chat
                .get(ChatLink {
                    message: target.message,
                    page: Some(target.page),
                })
                .map_err(WebError::internal)?
        {
            request.target.message = message.id;
        }
        if host
            .decide_workflow(&user.id, request)
            .await
            .map_err(super::workflows::error)?
        {
            return Ok(StatusCode::NO_CONTENT);
        }
        let (link, page) = decision_page(&host, target)?;
        if page.state != DecisionState::Pending {
            return Err(WebError::stale());
        }
        let a = authority(&host, link)?;
        inbox::apply(user, a.decision(request.answer)).await?;
        chat::reconcile(&host).await.map_err(WebError::internal)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(WebError::internal)?
}

fn authority(host: &crate::UserHost, link: ChatLink) -> WebResult<chat::Authority> {
    host.chat
        .authorities()
        .map_err(WebError::internal)?
        .into_iter()
        .find(|(target, _, _)| *target == link)
        .map(|(_, authority, _)| authority)
        .ok_or_else(WebError::missing)
}

pub(super) async fn revise(
    SelectedUser(user): SelectedUser,
    body: Result<Json<ChatDecisionRevision>, JsonRejection>,
) -> WebResult<StatusCode> {
    let Json(request) = body?;
    let (target, text) = match request {
        ChatDecisionRevision::Reopen { target } => (target, None),
        ChatDecisionRevision::Edit { target, text } => {
            if text.trim().is_empty() || text.len() > 16 * 1024 {
                return Err(WebError::bad_request());
            }
            (target, Some(text))
        }
    };
    tokio::spawn(async move {
        let host = user.host;
        let _guard = host.chat_sync.lock().await;
        chat::reconcile(&host).await.map_err(WebError::internal)?;
        let (link, page) = decision_page(&host, target)?;
        let chat::Authority::Approval(invocation) = authority(&host, link)? else {
            return Err(WebError::stale());
        };
        let request = match host.executor.status(&invocation.run).await {
            Ok(Status::AwaitingApproval(request))
                if text.is_some() && page.state == DecisionState::Pending =>
            {
                request
            }
            Ok(Status::ApprovalGrace { request, .. }) if page.change_until.is_some() => request,
            Ok(_) | Err(FlowError::MissingRun | FlowError::CatalogChanged) => {
                return Err(WebError::stale());
            }
            Err(err) => return Err(WebError::internal(err)),
        };
        if request.invocation != invocation {
            return Err(WebError::stale());
        }
        let edit = text
            .map(|text| {
                let port = chat::approval_text_port(&request).ok_or_else(WebError::stale)?;
                let mut bindings = request.inputs.clone();
                bindings.insert(port.into(), Value::Text(text));
                Ok::<_, WebError>(bindings)
            })
            .transpose()?;
        let now = host.clock.now_ms();
        let result = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(host.approvals.revise(&request, now, edit))
        });
        inbox::approval_result(result)?;
        chat::reconcile(&host).await.map_err(WebError::internal)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(WebError::internal)?
}

pub(super) async fn undo(
    SelectedUser(user): SelectedUser,
    body: Result<Json<ChatPageRevision>, JsonRejection>,
) -> WebResult<StatusCode> {
    let Json(target) = body?;
    tokio::spawn(async move {
        let host = user.host.clone();
        let _guard = host.chat_sync.lock().await;
        chat::reconcile(&host).await.map_err(WebError::internal)?;
        let (_, page) = decision_page(&host, target)?;
        let reversal = if page.undoable {
            host.chat.reversal(page.id).map_err(WebError::internal)?
        } else {
            None
        };
        let event = reversal.ok_or(WebError(
            StatusCode::CONFLICT,
            "this decision cannot be undone",
        ))?;
        blocking(move || {
            let source = format!("web-undo/{}", uuid::Uuid::new_v4());
            user.host
                .memory
                .put_source(
                    &source,
                    &serde_json::json!({"user":user.id,"undo":event}).to_string(),
                )
                .map_err(WebError::internal)?;
            user.host
                .memory
                .curator()
                .and_then(|curator| curator.undo_tag_merge(&source, event))
                .map_err(inbox::curation_error)?;
            Ok(())
        })
        .await?;
        chat::reconcile(&host).await.map_err(WebError::internal)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(WebError::internal)?
}

fn decision_page(
    host: &crate::UserHost,
    target: ChatPageRevision,
) -> WebResult<(ChatLink, DecisionPage)> {
    let link = ChatLink {
        message: target.message,
        page: Some(target.page),
    };
    let msg = host
        .chat
        .get(link)
        .map_err(WebError::internal)?
        .ok_or_else(WebError::missing)?;
    let page = msg
        .body
        .pages()
        .iter()
        .find(|page| page.id == target.page)
        .ok_or_else(WebError::missing)?;
    if page.revision != target.revision {
        return Err(WebError::stale());
    }
    Ok((
        ChatLink {
            message: msg.id,
            ..link
        },
        page.clone(),
    ))
}

pub(super) async fn automation_rule(
    SelectedUser(user): SelectedUser,
) -> WebResult<Json<Option<crate::automation::AutomationRule>>> {
    Ok(Json(
        user.host
            .chat
            .automation_rule()
            .map_err(WebError::internal)?,
    ))
}

pub(super) async fn automation_offer(
    SelectedUser(user): SelectedUser,
    body: Result<Json<ChatLink>, JsonRejection>,
) -> WebResult<Json<Option<crate::automation::AutomationCase>>> {
    let Json(target) = body?;
    let host = &user.host;
    let _guard = host.chat_sync.lock().await;
    if host
        .chat
        .automation_rule()
        .map_err(WebError::internal)?
        .is_some()
    {
        return Ok(Json(None));
    }
    Ok(Json(
        eligible_offer(host, target)
            .await
            .map_err(WebError::internal)?,
    ))
}

async fn eligible_offer(
    host: &crate::UserHost,
    target: ChatLink,
) -> crate::Result<Option<crate::automation::AutomationCase>> {
    use crate::{automation::AutomationCase, chat::Authority};
    let Some((
        _,
        Authority::Ask {
            sequence,
            invocation,
        },
        state,
    )) = host
        .chat
        .authorities()?
        .into_iter()
        .find(|(link, _, _)| *link == target)
    else {
        return Ok(None);
    };
    let yes = match state {
        DecisionState::Approved => true,
        DecisionState::Rejected => false,
        _ => return Ok(None),
    };
    let command = host
        .web
        .read_after(sequence - 1, 1)
        .await?
        .pop()
        .filter(|c| c.sequence() == sequence && c.invocation() == &invocation);
    Ok(command
        .as_ref()
        .and_then(|c| AutomationCase::offered(c, yes)))
}

pub(super) async fn set_automation(
    SelectedUser(user): SelectedUser,
    body: Result<Json<crate::automation::AutomationUpdate>, JsonRejection>,
) -> WebResult<Json<crate::automation::AutomationRule>> {
    use crate::automation::{AutomationCase, AutomationUpdate};
    let Json(update) = body?;
    let host = &user.host;
    let _guard = host.chat_sync.lock().await;
    let (expected, mode) = match update {
        AutomationUpdate::Offer { target, mode } => {
            if eligible_offer(host, target)
                .await
                .map_err(WebError::internal)?
                .is_none()
            {
                return Err(WebError::missing());
            }
            (None, mode)
        }
        AutomationUpdate::Edit {
            case: AutomationCase::LocalDeadlineReminder,
            revision,
            mode,
        } => (Some(revision), mode),
    };
    host.chat
        .set_automation(expected.as_deref(), mode, host.clock.now_ms())
        .map_err(WebError::internal)?
        .map(Json)
        .ok_or_else(WebError::stale)
}

pub(super) async fn automation_links(
    SelectedUser(user): SelectedUser,
    path: axum::extract::Path<MessageId>,
) -> WebResult<Json<Vec<i32>>> {
    Ok(Json(
        user.host
            .chat
            .automation_links(path.0)
            .map_err(WebError::internal)?,
    ))
}

#[cfg(test)]
mod delay_tests {
    use super::*;

    #[test]
    fn notice_names_the_authored_action_and_explains_when_it_will_run() {
        let card = DecisionCard {
            question: plain("Перенести 600 тыс. ₽ с маркетинга на партнёров?"),
            extra: None,
            draft: None,
            yes_label: "Да".into(),
            no_label: "Нет".into(),
            yes_outcome: Some("Перенесу 600 тыс. ₽".into()),
            no_outcome: Some("Откажу Павлу".into()),
            yes_not_done: Some("Ещё не перенёс 600 тыс. ₽".into()),
            no_not_done: Some("Ещё не отказал Павлу".into()),
        };
        for (cause, expected) in [
            (
                DeliveryDelay::Reach,
                "Ещё не перенёс 600 тыс. ₽: не удалось связаться с сервисом. Сделаю, как только он ответит.",
            ),
            (
                DeliveryDelay::Service,
                "Ещё не перенёс 600 тыс. ₽: сервис не подтвердил сохранение. Повторю, как только сервис ответит.",
            ),
            (
                DeliveryDelay::Unconfirmed,
                "Ещё не перенёс 600 тыс. ₽: ещё жду ответа сервиса. Сделаю, как только он ответит.",
            ),
        ] {
            assert_eq!(cause.notice(&card), expected);
        }
    }
}
