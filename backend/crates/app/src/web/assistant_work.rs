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
        user.host
            .chat
            .assistant_work(message)
            .map_err(WebError::internal)?
            .map(Json)
            .ok_or_else(WebError::missing)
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
