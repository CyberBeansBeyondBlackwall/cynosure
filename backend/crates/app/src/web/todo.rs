use super::{MockUser, SelectedUser, WebError, WebResult, blocking};
use crate::todo::{TodoLetter, TodoUpdate, TodoView};
use axum::{
    Json,
    extract::{
        Query,
        rejection::{JsonRejection, QueryRejection},
    },
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;

fn snapshot(user: &MockUser) -> WebResult<Json<TodoView>> {
    let now = DateTime::<Utc>::from_timestamp_millis(user.host.clock.now_ms())
        .ok_or_else(|| WebError::internal("invalid todo clock"))?;
    let zone: chrono_tz::Tz = user.time_zone.parse().map_err(WebError::internal)?;
    let mut view = user
        .host
        .todo
        .view(now.with_timezone(&zone).date_naive())
        .map_err(WebError::internal)?;
    view.waiting =
        crate::assignment_followup::waiting_rows(&user.host, now).map_err(WebError::internal)?;
    let memory = user.host.memory.reader();
    for row in &mut view.mail {
        if let crate::todo::TodoContent::Mail { person, .. } = &mut row.content {
            *person = super::entity_profile::sender(&memory, &row.source)
                .map_err(WebError::internal)?
                .map(|id| id.0);
        }
    }
    Ok(Json(view))
}

pub(super) async fn view(SelectedUser(user): SelectedUser) -> WebResult<Json<TodoView>> {
    blocking(move || snapshot(&user)).await
}

pub(super) async fn update(
    SelectedUser(user): SelectedUser,
    body: Result<Json<TodoUpdate>, JsonRejection>,
) -> WebResult<StatusCode> {
    let Json(input) = body?;
    blocking(move || {
        if !user.host.todo.update(input).map_err(WebError::internal)? {
            return Err(WebError(
                StatusCode::CONFLICT,
                "Задача изменилась; список обновлён.",
            ));
        }
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

#[derive(Deserialize)]
pub(super) struct LetterQuery {
    id: String,
}
pub(super) async fn letter(
    SelectedUser(user): SelectedUser,
    query: Result<Query<LetterQuery>, QueryRejection>,
) -> WebResult<Json<TodoLetter>> {
    let Query(LetterQuery { id }) = query?;
    blocking(move || {
        let source = user
            .host
            .todo
            .letter_source(&id)
            .map_err(WebError::internal)?
            .ok_or_else(WebError::missing)?;
        crate::todo::letter(&user.host.memory.reader(), &source)
            .map(Json)
            .map_err(WebError::internal)
    })
    .await
}
