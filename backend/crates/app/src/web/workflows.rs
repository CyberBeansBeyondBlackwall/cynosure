use axum::{Json, extract::rejection::JsonRejection, http::StatusCode};

use super::{SelectedUser, WebError, WebResult, blocking};
use crate::authored_workflows::{WorkflowError, WorkflowRule, WorkflowRuleUpdate};

pub(super) fn error(err: crate::Error) -> WebError {
    match err.downcast_ref::<WorkflowError>() {
        Some(WorkflowError::Uninstalled) => WebError::missing(),
        Some(WorkflowError::WrongActor) => WebError(StatusCode::FORBIDDEN, "wrong workflow actor"),
        Some(WorkflowError::Stale) => WebError::stale(),
        Some(_) => WebError(
            StatusCode::CONFLICT,
            "shown workflow is no longer admissible",
        ),
        None => WebError::internal(err),
    }
}

pub(super) async fn rules(SelectedUser(user): SelectedUser) -> WebResult<Json<Vec<WorkflowRule>>> {
    blocking(move || user.host.workflow_rules(&user.id).map(Json).map_err(error)).await
}

pub(super) async fn update(
    SelectedUser(user): SelectedUser,
    body: Result<Json<WorkflowRuleUpdate>, JsonRejection>,
) -> WebResult<StatusCode> {
    let Json(update) = body?;
    tokio::spawn(async move {
        user.host
            .update_workflow_rule(&user.id, update)
            .await
            .map_err(error)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(WebError::internal)?
}

use crate::authored_workflows::scenarios::{ScenarioChange, ScenarioDetail};
use axum::extract::Path;

pub(super) async fn changes(
    SelectedUser(user): SelectedUser,
) -> WebResult<Json<Vec<ScenarioChange>>> {
    blocking(move || {
        user.host
            .scenario_changes(&user.id)
            .map(Json)
            .map_err(error)
    })
    .await
}

pub(super) async fn detail(
    SelectedUser(user): SelectedUser,
    Path(revision): Path<i64>,
) -> WebResult<Json<ScenarioDetail>> {
    blocking(move || {
        user.host
            .scenario_detail(&user.id, revision)
            .map(Json)
            .map_err(error)
    })
    .await
}

pub(super) async fn viewed(
    SelectedUser(user): SelectedUser,
    Path(revision): Path<i64>,
) -> WebResult<StatusCode> {
    blocking(move || {
        user.host
            .scenario_viewed(&user.id, revision)
            .map(|()| StatusCode::NO_CONTENT)
            .map_err(error)
    })
    .await
}
