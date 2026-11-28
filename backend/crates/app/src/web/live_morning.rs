use std::sync::Arc;

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::get,
};

use super::{WebError, WebResult};
use crate::live_morning::{Demo, Phase};

pub(super) fn routes(demo: Arc<Demo>) -> Router {
    let mut router = Router::new().route("/debug/live-morning", get(phase).post(start));
    if demo.meeting_phase().is_some() {
        router = router.route(
            "/debug/meeting-protocol",
            get(meeting_phase).post(start_meeting),
        );
    }
    router.with_state(demo)
}

async fn phase(State(demo): State<Arc<Demo>>) -> Json<Phase> {
    Json(demo.phase())
}

async fn start(State(demo): State<Arc<Demo>>, headers: HeaderMap) -> WebResult<Json<Phase>> {
    explicit_start(&headers)?;
    Ok(Json(demo.start()))
}

async fn meeting_phase(State(demo): State<Arc<Demo>>) -> WebResult<Json<Phase>> {
    demo.meeting_phase()
        .map(Json)
        .ok_or(WebError(StatusCode::NOT_FOUND, "meeting demo unavailable"))
}

async fn start_meeting(
    State(demo): State<Arc<Demo>>,
    headers: HeaderMap,
) -> WebResult<Json<Phase>> {
    explicit_start(&headers)?;
    demo.start_meeting().map(Json).ok_or(WebError(
        StatusCode::CONFLICT,
        "publish the demo morning first",
    ))
}

fn explicit_start(headers: &HeaderMap) -> WebResult<()> {
    // The shared origin guard and this header keep form submissions out.
    if headers
        .get("x-cynosure-live-morning")
        .is_none_or(|v| v != "start")
    {
        return Err(WebError(
            StatusCode::FORBIDDEN,
            "explicit demo start required",
        ));
    }
    Ok(())
}
