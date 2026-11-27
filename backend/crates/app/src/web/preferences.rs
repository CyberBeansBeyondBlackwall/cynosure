use axum::{
    Json,
    extract::{Path, rejection::JsonRejection},
};
use cynosure_contract::chat::MessageId;
use serde::Deserialize;

use super::{SelectedUser, WebError, WebResult, blocking};
use crate::workflow_repo::{
    CommitId,
    preferences::{Edit, EditError, Preferences, Section},
};

#[derive(Deserialize)]
pub(super) struct Update {
    section: Section,
    expected: Option<CommitId>,
    #[serde(flatten)]
    edit: Edit,
}

pub(super) async fn read(SelectedUser(user): SelectedUser) -> WebResult<Json<Preferences>> {
    blocking(move || {
        user.host
            .preference_repo()
            .ok_or_else(WebError::missing)?
            .preferences(true)
            .map(Json)
            .map_err(WebError::internal)
    })
    .await
}

pub(super) async fn change(
    SelectedUser(user): SelectedUser,
    body: Result<Json<Update>, JsonRejection>,
) -> WebResult<Json<Preferences>> {
    let Json(update) = body?;
    blocking(move || {
        let host = &user.host;
        let repo = host.preference_repo().ok_or_else(WebError::missing)?;
        let restore = matches!(update.edit, Edit::Restore { .. });
        let (message, notice) = match (update.section, restore) {
            (Section::Instructions, false) => {
                ("Save user instructions", "Изменены ваши инструкции")
            }
            (Section::Instructions, true) => (
                "Restore user instructions",
                "Восстановлена версия ваших инструкций",
            ),
            (Section::Rules, false) => ("Edit learned rules", "Изменены запомненные правила"),
            (Section::Rules, true) => (
                "Restore learned rules",
                "Восстановлена версия запомненных правил",
            ),
        };
        if let Some(commit) = repo
            .change_preference(
                update.section,
                update.expected.as_ref(),
                update.edit,
                message,
            )
            .map_err(|err| match err {
                EditError::Invalid => WebError::bad_request(),
                EditError::Stale => WebError::stale(),
                EditError::Store(error) => WebError::internal(error),
            })?
        {
            host.chat
                .publish_preference(&commit, update.section, notice, host.clock.now_ms(), None)
                .map_err(WebError::internal)?;
        }
        repo.preferences(true).map(Json).map_err(WebError::internal)
    })
    .await
}

pub(super) async fn notice(
    SelectedUser(user): SelectedUser,
    Path(id): Path<MessageId>,
) -> WebResult<Json<Option<Section>>> {
    blocking(move || {
        user.host
            .chat
            .preference_notice(id)
            .map(Json)
            .map_err(WebError::internal)
    })
    .await
}
