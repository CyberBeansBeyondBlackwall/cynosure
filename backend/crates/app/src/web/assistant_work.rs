use axum::{
    Json,
    extract::{Path, Query, rejection::QueryRejection},
};
use chrono::{DateTime, Days, Utc};
use cynosure_contract::chat::{ChatBody, ChatLink, MessageId};
use serde::Deserialize;

use crate::assistant_work::{self, AssistantWork, WorkConversation};

use super::{SelectedUser, WebError, WebResult, blocking};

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
    let now = DateTime::<Utc>::from_timestamp_millis(user.host.clock.now_ms())
        .ok_or_else(|| WebError::internal("invalid clock"))?;
    let (zone, date, through) = if let Some(id) = query.morning {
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
            date, time_zone, ..
        } = message.body
        else {
            return Err(WebError::missing());
        };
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
    assistant_work::report(&user.host, zone, date, after, through)
        .await
        .map(Json)
        .map_err(WebError::internal)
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
