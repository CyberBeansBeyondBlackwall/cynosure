use super::{MockUser, SelectedUser, WebError, WebResult};
use axum::{Json, Router, routing::get};
use cynosure_contract::chat::ChatDay;

pub(super) fn routes() -> Router<MockUser> {
    Router::new().route("/chat/day", get(latest))
}

/// `/день` shows the same widget as the latest morning digest, read afresh.
async fn latest(SelectedUser(user): SelectedUser) -> WebResult<Json<ChatDay>> {
    let digest = crate::morning_digest::latest(&user.host)
        .await
        .map_err(WebError::internal)?
        .ok_or_else(WebError::missing)?;
    let (day, day_groups) =
        crate::chat::widget::day_entries(&digest).map_err(WebError::internal)?;
    Ok(Json(ChatDay {
        date: digest.date,
        time_zone: digest.time_zone,
        day,
        day_groups,
    }))
}
