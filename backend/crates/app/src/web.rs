mod access;
mod actions;
mod assistant_name;
mod assistant_work;
mod chat;
mod day;
pub(crate) mod entity_profile;
pub(crate) mod inbox;
mod live_morning;
mod memory;
mod mini_app;
#[cfg(unix)]
mod preferences;
mod todo;
mod workflows;

use std::{collections::HashMap, path::PathBuf, sync::Arc};

pub use access::WebConfig;

use axum::{
    Json, Router,
    extract::{
        FromRequestParts, Request,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderValue, StatusCode, header, request::Parts, uri::Authority},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use sha2::{Digest, Sha256};
use tower_http::{services::ServeDir, set_header::SetResponseHeaderLayer};

use crate::{UserHost, api};

/// All requests map to the provisioned local user. Never use as production auth.
#[derive(Clone)]
pub struct MockUser {
    id: String,
    host: Arc<UserHost>,
    time_zone: String,
    outbox_scope: HeaderValue,
}

impl MockUser {
    pub fn new(id: String, host: Arc<UserHost>) -> Self {
        Self {
            outbox_scope: Self::outbox_scope(&id),
            id,
            host,
            time_zone: "UTC".into(),
        }
    }

    pub(crate) fn with_outbox_scope(mut self, scope: &str) -> Self {
        self.outbox_scope = Self::outbox_scope(scope);
        self
    }

    fn outbox_scope(id: &str) -> HeaderValue {
        let scope = Sha256::digest(format!("cynosure-outbox:{id}"));
        HeaderValue::from_str(&format!("{scope:x}")).expect("hex header")
    }

    /// User provisioning, never a parameter on the memory endpoint.
    pub fn with_time_zone(mut self, name: String) -> crate::Result<Self> {
        let valid = name.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_+-.".contains(&b))
        }) && std::fs::read(std::path::Path::new("/usr/share/zoneinfo").join(&name))
            .is_ok_and(|data| data.starts_with(b"TZif"));
        if !valid {
            return Err("expected an installed IANA time zone".into());
        }
        self.time_zone = name;
        Ok(self)
    }
}

struct SelectedUser(MockUser);

impl FromRequestParts<()> for SelectedUser {
    type Rejection = WebError;

    async fn from_request_parts(parts: &mut Parts, _state: &()) -> Result<Self, Self::Rejection> {
        let state = parts
            .extensions
            .get::<MockUser>()
            .ok_or(WebError(StatusCode::UNAUTHORIZED, "account required"))?;
        // An outbox scope is an assertion about the selected account, never
        // a credential or a selector. Check it in the authenticated request.
        if parts
            .headers
            .get("x-cynosure-outbox-scope")
            .is_some_and(|scope| scope != state.outbox_scope)
        {
            return Err(WebError(StatusCode::PRECONDITION_FAILED, "account changed"));
        }
        Ok(Self(state.clone()))
    }
}

pub fn router(user: MockUser, assets: PathBuf) -> Router {
    build_router(user, assets, None, None, HashMap::new(), None)
}

pub(crate) fn with_live_morning(
    user: MockUser,
    assets: PathBuf,
    demo: Arc<crate::live_morning::Demo>,
) -> Router {
    build_router(user, assets, None, None, HashMap::new(), Some(demo))
}

fn build_router(
    browser: MockUser,
    assets: PathBuf,
    origin: Option<access::PublicOrigin>,
    telegram: Option<mini_app::MiniApp>,
    users: HashMap<String, MockUser>,
    demo: Option<Arc<crate::live_morning::Demo>>,
) -> Router {
    let api = Router::new()
        .merge(demo.map(live_morning::routes).unwrap_or_default())
        .merge(profile_routes())
        .route(
            "/assistant-name",
            get(assistant_name::read).post(assistant_name::change),
        )
        .route("/assistant-work", get(assistant_work::report))
        .route(
            "/assistant-work/messages/{message}",
            get(assistant_work::saved_report),
        )
        .route(
            "/assistant-work/conversation/{source}",
            get(assistant_work::conversation),
        )
        .route("/chat", get(chat::history).post(chat::send))
        .route("/chat/events", get(chat::events))
        .route("/chat/messages/{message}", get(chat::message))
        .route("/chat/mail/{sequence}", get(chat::mail_notice))
        .route("/chat/messages/{message}/read", post(chat::read))
        .route("/chat/decisions", post(chat::decide))
        .route("/chat/action-delays", post(chat::action_delays))
        .route("/chat/decisions/undo", post(chat::undo))
        .route("/chat/decisions/revise", post(chat::revise))
        .route(
            "/chat/automation",
            get(chat::automation_rule).post(chat::set_automation),
        )
        .route("/chat/automation/offer", post(chat::automation_offer))
        .route(
            "/chat/automation/links/{message}",
            get(chat::automation_links),
        )
        .route("/workflows/changes", get(workflows::changes))
        .route(
            "/workflows/changes/{revision}",
            get(workflows::detail).post(workflows::viewed),
        )
        .route(
            "/workflows/rules",
            get(workflows::rules).post(workflows::update),
        )
        .merge(entity_profile::routes())
        .merge(day::routes())
        .route("/todo", get(todo::view).post(todo::update))
        .route("/todo/letter", get(todo::letter))
        .route("/inbox", get(inbox::get_inbox))
        .route("/events", get(inbox::events))
        .route("/decisions", post(inbox::decide))
        .route("/decisions/synonym-preview", post(inbox::preview))
        .route("/memory/entities", get(memory::entities))
        .route("/memory/entity", get(memory::entity))
        .route("/memory/source", get(memory::source))
        .route("/memory/tags", get(memory::tags))
        .fallback(|| async { WebError::missing() })
        .layer(middleware::from_fn(actions::deduplicate))
        .layer(SetResponseHeaderLayer::overriding(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ));
    let jury = telegram.as_ref().and_then(mini_app::MiniApp::jury);
    let browser_api = match jury.clone() {
        Some(jury) => api.clone().layer(middleware::from_fn(move |req, next| {
            mini_app::select_team(jury.clone(), req, next)
        })),
        None => api.clone().layer(axum::Extension(browser)),
    };
    let browser = Router::new()
        .nest("/api", browser_api)
        .fallback_service(ServeDir::new(assets.clone()));
    let browser = match origin {
        Some(origin) => browser.layer(middleware::from_fn(move |req, next| {
            access::public_request(origin.clone(), req, next)
        })),
        None => browser.layer(middleware::from_fn(local_request)),
    };
    match telegram {
        // Mount the whole router so both /telegram and /telegram/ use its
        // static fallback and response headers.
        Some(tg) => browser.nest_service(
            "/telegram",
            tg.router(
                api,
                assets.join("telegram"),
                Arc::new(if jury.is_some() {
                    HashMap::new()
                } else {
                    users
                }),
            )
            .into_service(),
        ),
        None => browser,
    }
}

async fn local_request(request: Request, next: Next) -> Response {
    // Local demo only: reject non-loopback authorities (including DNS rebinding)
    // and browser cross-origin requests. No CORS or alternate identity headers.
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok());
    let is_local = host
        .and_then(|h| h.parse::<Authority>().ok())
        .is_some_and(|a| {
            a.as_str().find('@').is_none()
                && matches!(a.host(), "localhost" | "127.0.0.1" | "[::1]")
        });
    let origin = request.headers().get(header::ORIGIN);
    let same_origin = origin
        .is_none_or(|o| host.is_some_and(|h| o.as_bytes() == format!("http://{h}").as_bytes()));
    if !is_local || !same_origin {
        return WebError(StatusCode::FORBIDDEN, "local same-origin requests only").into_response();
    }
    next.run(request).await
}

#[derive(Debug)]
pub(crate) struct WebError(StatusCode, &'static str);

type WebResult<T> = Result<T, WebError>;

impl WebError {
    fn bad_request() -> Self {
        Self(StatusCode::BAD_REQUEST, "invalid query or cursor")
    }
    fn missing() -> Self {
        Self(StatusCode::NOT_FOUND, "not found")
    }
    fn stale() -> Self {
        Self(StatusCode::CONFLICT, "decision is stale; refresh")
    }
    fn internal(err: impl std::fmt::Display) -> Self {
        eprintln!("web request: {err}");
        Self(StatusCode::INTERNAL_SERVER_ERROR, "internal service error")
    }
}

impl From<JsonRejection> for WebError {
    fn from(err: JsonRejection) -> Self {
        Self(err.status(), "invalid JSON request")
    }
}
impl From<QueryRejection> for WebError {
    fn from(_: QueryRejection) -> Self {
        Self::bad_request()
    }
}
impl IntoResponse for WebError {
    fn into_response(self) -> Response {
        (
            self.0,
            Json(api::ApiError {
                error: self.1.into(),
            }),
        )
            .into_response()
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> WebResult<T> + Send + 'static,
) -> WebResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(WebError::internal)?
}

fn event_after(after: Option<&str>) -> WebResult<i64> {
    after.map_or(Ok(0), |after| {
        after
            .parse::<i64>()
            .ok()
            .filter(|n| *n >= 0)
            .ok_or_else(WebError::bad_request)
    })
}

fn page_limit(limit: Option<u32>) -> WebResult<u32> {
    let limit = limit.unwrap_or(50);
    (1..=100)
        .contains(&limit)
        .then_some(limit)
        .ok_or_else(WebError::bad_request)
}

fn page<T>(
    mut rows: Vec<T>,
    limit: u32,
    cursor: impl FnOnce(&T) -> String,
) -> (Vec<T>, Option<String>) {
    if rows.len() > limit as usize {
        rows.truncate(limit as usize);
        let next = rows.last().map(cursor);
        (rows, next)
    } else {
        (rows, None)
    }
}

impl std::fmt::Display for WebError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.1)
    }
}
impl std::error::Error for WebError {}

// Exercise the same user decision ingress in the listener-free preview check.
pub(crate) async fn check_chat_decision(
    user: MockUser,
    decision: cynosure_contract::chat::ChatDecision,
) -> crate::Result<()> {
    chat::decide(SelectedUser(user), Ok(Json(decision))).await?;
    Ok(())
}

fn profile_routes() -> Router {
    let routes = Router::new();
    #[cfg(unix)]
    let routes = routes
        .route(
            "/assistant-profile",
            get(preferences::read).post(preferences::change),
        )
        .route(
            "/assistant-profile/notices/{message}",
            get(preferences::notice),
        );
    routes
}

#[cfg(test)]
pub(crate) fn jury_fixture_router(
    jury: Arc<crate::jury::State>,
    browser: MockUser,
    assets: PathBuf,
    origin: String,
    token: &str,
    mapped: u64,
) -> crate::Result<Router> {
    let origin = access::PublicOrigin::parse(origin)?;
    let mut telegram =
        mini_app::MiniApp::new(origin.clone(), token, [(mapped, browser.id.clone())].into());
    telegram.enable_jury(jury)?;
    Ok(build_router(
        browser,
        assets,
        Some(origin),
        Some(telegram),
        HashMap::new(),
        None,
    ))
}
