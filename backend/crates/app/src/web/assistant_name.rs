use axum::{Json, extract::rejection::JsonRejection, http::StatusCode};
use serde::{Deserialize, Serialize};

use super::{SelectedUser, WebError, WebResult, blocking};

#[derive(Deserialize, Serialize)]
pub(super) struct Name {
    name: String,
}

pub(super) async fn read(SelectedUser(user): SelectedUser) -> WebResult<Json<Name>> {
    blocking(move || {
        let name = user
            .host
            .chat
            .assistant_name()
            .map_err(WebError::internal)?;
        Ok(Json(Name { name }))
    })
    .await
}

pub(super) async fn change(
    SelectedUser(user): SelectedUser,
    body: Result<Json<Name>, JsonRejection>,
) -> WebResult<Json<Name>> {
    let Json(Name { name }) = body?;
    let name = name.trim().to_owned();
    if name.is_empty()
        || name.chars().count() > 40
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return Err(WebError(
            StatusCode::BAD_REQUEST,
            "Введите имя в одну строку, от 1 до 40 символов.",
        ));
    }
    blocking(move || {
        user.host
            .chat
            .set_assistant_name(&name)
            .map_err(WebError::internal)?;
        Ok(Json(Name { name }))
    })
    .await
}
