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
    Router::new()
        .route("/debug/live-morning", get(phase).post(start))
        .with_state(demo)
}

async fn phase(State(demo): State<Arc<Demo>>) -> Json<Phase> {
    Json(demo.phase())
}

async fn start(State(demo): State<Arc<Demo>>, headers: HeaderMap) -> WebResult<Json<Phase>> {
    // In addition to the shared loopback/origin guard, reject form and other
    // simple requests. There is no CORS route for the preflight.
    if headers
        .get("x-cynosure-live-morning")
        .is_none_or(|v| v != "start")
    {
        return Err(WebError(
            StatusCode::FORBIDDEN,
            "explicit demo start required",
        ));
    }
    Ok(Json(demo.start()))
}
