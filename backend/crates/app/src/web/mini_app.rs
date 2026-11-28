use std::{
    collections::HashMap,
    io::Write as _,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Request, State, rejection::JsonRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::post,
};
use futures_util::StreamExt;
use ring::{
    digest, hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Deserializer, Serialize};
use tower_http::{services::ServeDir, set_header::SetResponseHeaderLayer};

use super::{MockUser, WebError, WebResult, access::PublicOrigin};
use crate::telegram::init_data::{self, MAX_AGE, MAX_INIT_DATA};

const RETIRED_SCOPE: &str = "x-cynosure-retired-outbox-scope";
const COOKIE: &str = "__Secure-cynosure-telegram";
const SESSION_TTL: u64 = 3600;
const CAPACITY: usize = 1024;

#[derive(Clone)]
pub(super) struct MiniApp {
    origin: PublicOrigin,
    key: Arc<hmac::Key>,
    mapping: Arc<HashMap<u64, String>>,
    store: Arc<Mutex<Store>>,
    jury: Option<Arc<crate::jury::State>>,
    wall_time: Arc<dyn Fn() -> u64 + Send + Sync>,
    diagnostic: Arc<dyn Fn(&str) + Send + Sync>,
}

type Users = Arc<HashMap<String, MockUser>>;

struct Account {
    user: MockUser,
    live: Option<tokio::sync::watch::Receiver<()>>,
}

#[derive(Default)]
struct Store {
    redeemed: HashMap<[u8; 32], Redemption>,
    sessions: HashMap<String, Session>,
}

struct Redemption {
    expires: u64,
    session_id: String,
    launch_key_digest: Option<digest::Digest>,
    retired_scope: Option<HeaderValue>,
}

struct Session {
    telegram_id: u64,
    scope: HeaderValue,
    expires: u64,
    proof: [u8; 32],
}

impl MiniApp {
    pub(super) fn new(origin: PublicOrigin, token: &str, mapping: HashMap<u64, String>) -> Self {
        Self {
            origin,
            key: Arc::new(init_data::key(token)),
            mapping: Arc::new(mapping),
            store: Arc::default(),
            jury: None,
            wall_time: Arc::new(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs())
            }),
            diagnostic: Arc::new(|line| {
                let _ = writeln!(std::io::stderr().lock(), "{line}");
            }),
        }
    }

    pub(super) fn enable_jury(&mut self, jury: Arc<crate::jury::State>) -> crate::Result<()> {
        jury.set_mapped(self.mapping.keys().copied())?;
        self.jury = Some(jury);
        Ok(())
    }

    pub(super) fn jury(&self) -> Option<Arc<crate::jury::State>> {
        self.jury.clone()
    }

    fn account(&self, id: u64, users: &Users) -> WebResult<Option<Account>> {
        if let Some(jury) = &self.jury {
            return Ok(jury
                .user(id)
                .map_err(|_| unavailable())?
                .map(|(user, live)| Account {
                    user,
                    live: Some(live),
                }));
        }
        Ok(self
            .mapping
            .get(&id)
            .and_then(|mapped| users.get(mapped))
            .cloned()
            .map(|user| Account { user, live: None }))
    }

    pub(super) fn all_mapped_users(&self, provisioned: impl Fn(&str) -> bool) -> bool {
        self.mapping.values().all(|id| provisioned(id))
    }

    pub(super) fn router(self, api: Router, assets: PathBuf, users: Users) -> Router {
        let state = (self, users);
        let api_state = state.clone();
        let api = api.layer(middleware::from_fn(move |req, next| {
            authenticate(api_state.clone(), req, next)
        }));
        let origin = state.0.origin.clone();
        let diagnostics = state.0.clone();
        Router::new()
            .route(
                "/session",
                post(exchange).layer(DefaultBodyLimit::max(MAX_INIT_DATA * 2)),
            )
            .route(
                "/launch-failure",
                post(launch_failure).layer(DefaultBodyLimit::max(512)),
            )
            .with_state(state)
            .nest("/api", api)
            .fallback_service(ServeDir::new(assets))
            .layer(middleware::from_fn(move |req: Request, next| {
                let origin = origin.clone();
                let diagnostics = diagnostics.clone();
                async move {
                    let session = req.uri().path() == "/session";
                    let response = super::access::public_request(origin, req, next).await;
                    if session {
                        let status = response.status();
                        let rejection = match status {
                            StatusCode::FORBIDDEN => Some(SessionRejection::Origin),
                            StatusCode::METHOD_NOT_ALLOWED => Some(SessionRejection::Method),
                            _ => None,
                        };
                        if let Some(rejection) = rejection {
                            let mut rejected =
                                diagnostics.reject(status, rejection).into_response();
                            if let Some(allow) = response.headers().get(header::ALLOW) {
                                rejected.headers_mut().insert(header::ALLOW, allow.clone());
                            }
                            return rejected;
                        }
                    }
                    response
                }
            }))
            .layer(SetResponseHeaderLayer::overriding(
                header::CACHE_CONTROL,
                HeaderValue::from_static("no-store"),
            ))
            .layer(SetResponseHeaderLayer::overriding(
                header::REFERRER_POLICY,
                HeaderValue::from_static("same-origin"),
            ))
    }

    fn reject(&self, status: StatusCode, reason: SessionRejection) -> SessionError {
        if let Ok(details) = serde_json::to_string(&reason) {
            (self.diagnostic)(&format!(
                "telegram_session_rejected status={} {details}",
                status.as_u16()
            ));
        }
        SessionError(status, reason.code())
    }
}

fn denied() -> WebError {
    WebError(StatusCode::UNAUTHORIZED, "Telegram authentication required")
}

fn unavailable() -> WebError {
    WebError(
        StatusCode::SERVICE_UNAVAILABLE,
        "Telegram session unavailable",
    )
}

fn session_cookie(headers: &HeaderMap) -> Result<Option<&str>, ()> {
    let mut found = None;
    for header in headers.get_all(header::COOKIE) {
        for pair in header.to_str().map_err(|_| ())?.split(';') {
            let pair = pair.trim();
            if pair == COOKIE {
                return Err(());
            }
            if let Some((_, value)) = pair.split_once('=').filter(|(k, _)| *k == COOKIE) {
                if found.is_some()
                    || value.len() != 64
                    || !value.bytes().all(|c| c.is_ascii_hexdigit())
                {
                    return Err(());
                }
                found = Some(value);
            }
        }
    }
    Ok(found)
}

fn deserialize_launch_key<'de, D>(deserializer: D) -> Result<Option<digest::Digest>, D::Error>
where
    D: Deserializer<'de>,
{
    let key = String::deserialize(deserializer)?;
    if key.len() != 64 || !key.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(serde::de::Error::custom("invalid launch key"));
    }
    Ok(Some(digest::digest(
        &digest::SHA256,
        key.to_ascii_lowercase().as_bytes(),
    )))
}

fn set_session_cookie(response: &mut Response, id: &str, max_age: u64) {
    let value =
        format!("{COOKIE}={id}; Max-Age={max_age}; Path=/telegram; Secure; HttpOnly; SameSite=Lax");
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&value).expect("ASCII cookie"),
    );
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Exchange {
    init_data: String,
    #[serde(default, deserialize_with = "deserialize_launch_key")]
    launch_key: Option<digest::Digest>,
}

#[derive(Serialize)]
struct Launch {
    start_param: Option<String>,
}

#[derive(Serialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
enum SessionRejection {
    Origin,
    Method,
    InvalidBody,
    UserNotAdmitted {
        telegram_id: u64,
    },
    WorkspaceLookupFailed {
        telegram_id: u64,
    },
    ReplayCookie {
        telegram_id: u64,
    },
    SessionStoreUnavailable {
        telegram_id: u64,
    },
    SessionCapacity {
        telegram_id: u64,
    },
    SessionIdUnavailable {
        telegram_id: u64,
    },
    #[serde(untagged)]
    Proof(init_data::Rejection),
}

impl SessionRejection {
    fn code(&self) -> SessionCode {
        match self {
            Self::UserNotAdmitted { .. } => SessionCode::NotAdmitted,
            Self::Proof(init_data::Rejection::AuthDateTooOld { .. }) => SessionCode::StaleInitData,
            Self::Proof(_) | Self::InvalidBody => SessionCode::InvalidInitData,
            Self::WorkspaceLookupFailed { .. }
            | Self::SessionStoreUnavailable { .. }
            | Self::SessionCapacity { .. }
            | Self::SessionIdUnavailable { .. } => SessionCode::SessionUnavailable,
            Self::Origin | Self::Method | Self::ReplayCookie { .. } => SessionCode::SessionRejected,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum SessionCode {
    NotAdmitted,
    StaleInitData,
    InvalidInitData,
    SessionUnavailable,
    SessionRejected,
}

struct SessionError(StatusCode, SessionCode);

impl IntoResponse for SessionError {
    fn into_response(self) -> Response {
        #[derive(Serialize)]
        struct Failure {
            code: SessionCode,
        }
        (self.0, Json(Failure { code: self.1 })).into_response()
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum LaunchStage {
    NoTelegram,
    EmptyInitData,
    SessionHttp,
    NetworkError,
    InvalidSessionResponse,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LaunchFailure {
    stage: LaunchStage,
    #[serde(skip_serializing_if = "Option::is_none")]
    platform: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    attempt: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
}

impl LaunchFailure {
    fn is_valid(&self) -> bool {
        fn metadata(value: &str) -> bool {
            value.len() <= 32
                && value
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                && value
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        }

        (1..=6).contains(&self.attempt)
            && self.platform.as_deref().is_none_or(metadata)
            && self.version.as_deref().is_none_or(metadata)
            && match self.stage {
                LaunchStage::SessionHttp => self
                    .status
                    .is_some_and(|status| (300..=599).contains(&status)),
                _ => self.status.is_none(),
            }
    }
}

async fn launch_failure(
    State((app, _)): State<(MiniApp, Users)>,
    failure: Result<Json<LaunchFailure>, JsonRejection>,
) -> WebResult<StatusCode> {
    let Json(failure) = failure?;
    if !failure.is_valid() {
        return Err(WebError(
            StatusCode::BAD_REQUEST,
            "invalid launch diagnostic",
        ));
    }
    if let Ok(details) = serde_json::to_string(&failure) {
        (app.diagnostic)(&format!("telegram_launch_failure {details}"));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn exchange(
    State((app, users)): State<(MiniApp, Users)>,
    headers: HeaderMap,
    json: Result<Json<Exchange>, JsonRejection>,
) -> Result<impl IntoResponse, SessionError> {
    let Json(Exchange {
        init_data,
        launch_key,
    }) = json.map_err(|error| app.reject(error.status(), SessionRejection::InvalidBody))?;
    let now = (app.wall_time)();
    let proof = init_data::verify(&app.key, &init_data, now)
        .map_err(|reason| app.reject(StatusCode::UNAUTHORIZED, SessionRejection::Proof(reason)))?;
    let telegram_id = proof.telegram_id;
    let account = app
        .account(telegram_id, &users)
        .map_err(|WebError(status, _)| {
            app.reject(
                status,
                SessionRejection::WorkspaceLookupFailed { telegram_id },
            )
        })?
        .ok_or_else(|| {
            let stage = if app.mapping.contains_key(&telegram_id) {
                SessionRejection::WorkspaceLookupFailed { telegram_id }
            } else {
                SessionRejection::UserNotAdmitted { telegram_id }
            };
            app.reject(StatusCode::UNAUTHORIZED, stage)
        })?;
    let mut store = app.store.lock().map_err(|_| {
        app.reject(
            StatusCode::SERVICE_UNAVAILABLE,
            SessionRejection::SessionStoreUnavailable { telegram_id },
        )
    })?;
    let Store { redeemed, sessions } = &mut *store;
    redeemed.retain(|_, redemption| redemption.expires >= now);
    sessions.retain(|_, session| session.expires > now);
    let mut response = Json(Launch {
        start_param: proof.start_param,
    })
    .into_response();
    let scope = account.user.outbox_scope;
    let cookie = session_cookie(&headers);
    if let Some(redemption) = redeemed.get_mut(&proof.hash) {
        let rejected = || {
            app.reject(
                StatusCode::UNAUTHORIZED,
                SessionRejection::ReplayCookie { telegram_id },
            )
        };
        let reissue = match cookie {
            Ok(Some(id)) if id == redemption.session_id => false,
            Ok(previous)
                if previous.is_none_or(|id| !sessions.contains_key(id))
                    && launch_key
                        .as_ref()
                        .zip(redemption.launch_key_digest.as_ref())
                        .is_some_and(|(sent, stored)| sent.as_ref() == stored.as_ref()) =>
            {
                true
            }
            _ => return Err(rejected()),
        };
        let session = sessions
            .get_mut(&redemption.session_id)
            .filter(|session| {
                session.proof == proof.hash
                    && session.telegram_id == telegram_id
                    && (!reissue || session.scope == scope)
            })
            .ok_or_else(rejected)?;
        if reissue {
            // A lost response can be recovered only by the original launch.
            set_session_cookie(&mut response, &redemption.session_id, session.expires - now);
            if let Some(retired_scope) = &redemption.retired_scope {
                response
                    .headers_mut()
                    .insert(RETIRED_SCOPE, retired_scope.clone());
            }
        }
        if session.scope != scope {
            redemption.launch_key_digest = None;
            redemption.retired_scope = None;
        }
        retire_scope(&mut response, session, telegram_id, &scope);
        session.scope = scope;
        return Ok(response);
    }
    // Never evict a live redemption to admit another proof. Sessions and
    // replay records are independently bounded and deliberately process-local.
    if redeemed.len() >= CAPACITY || sessions.len() >= CAPACITY {
        return Err(app.reject(
            StatusCode::SERVICE_UNAVAILABLE,
            SessionRejection::SessionCapacity { telegram_id },
        ));
    }
    let mut random = [0; 32];
    SystemRandom::new().fill(&mut random).map_err(|_| {
        app.reject(
            StatusCode::SERVICE_UNAVAILABLE,
            SessionRejection::SessionIdUnavailable { telegram_id },
        )
    })?;
    use std::fmt::Write;
    let mut id = String::with_capacity(64);
    for byte in random {
        write!(id, "{byte:02x}").expect("write to string");
    }
    if sessions.contains_key(&id) {
        return Err(app.reject(
            StatusCode::SERVICE_UNAVAILABLE,
            SessionRejection::SessionIdUnavailable { telegram_id },
        ));
    }
    if let Some(old) = cookie.ok().flatten().and_then(|id| sessions.remove(id)) {
        retire_scope(&mut response, &old, telegram_id, &scope);
    }
    redeemed.insert(
        proof.hash,
        Redemption {
            expires: proof.auth_date.saturating_add(MAX_AGE),
            session_id: id.clone(),
            launch_key_digest: launch_key,
            retired_scope: response.headers().get(RETIRED_SCOPE).cloned(),
        },
    );
    set_session_cookie(&mut response, &id, SESSION_TTL);
    sessions.insert(
        id,
        Session {
            telegram_id,
            scope,
            expires: now.saturating_add(SESSION_TTL),
            proof: proof.hash,
        },
    );
    Ok(response)
}

fn retire_scope(response: &mut Response, session: &Session, id: u64, scope: &HeaderValue) {
    if session.telegram_id == id && session.scope != scope {
        response
            .headers_mut()
            .insert(RETIRED_SCOPE, session.scope.clone());
    }
}

pub(super) async fn select_team(
    jury: Arc<crate::jury::State>,
    request: Request,
    next: Next,
) -> Response {
    let Ok(Some((user, live))) = jury.team_user() else {
        return unavailable().into_response();
    };
    serve_account(
        Account {
            user,
            live: Some(live),
        },
        request,
        next,
        None,
    )
    .await
}

async fn authenticate((app, users): (MiniApp, Users), request: Request, next: Next) -> Response {
    let now = (app.wall_time)();
    let Some((id, scope, remaining)) =
        session_cookie(request.headers())
            .ok()
            .flatten()
            .and_then(|id| {
                let store = app.store.lock().ok()?;
                let session = store.sessions.get(id)?;
                let remaining = session
                    .expires
                    .checked_sub(now)
                    .filter(|remaining| *remaining > 0)?;
                Some((session.telegram_id, session.scope.clone(), remaining))
            })
    else {
        return denied().into_response();
    };
    let account = match app.account(id, &users) {
        Ok(Some(account)) if account.user.outbox_scope == scope => account,
        Ok(Some(_)) => {
            let mut response =
                WebError(StatusCode::PRECONDITION_FAILED, "demo was reset").into_response();
            response.headers_mut().insert(RETIRED_SCOPE, scope);
            return response;
        }
        Ok(None) => return denied().into_response(),
        Err(err) => return err.into_response(),
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(remaining);
    serve_account(account, request, next, Some(deadline)).await
}

async fn serve_account(
    account: Account,
    mut request: Request,
    next: Next,
    deadline: Option<tokio::time::Instant>,
) -> Response {
    request.extensions_mut().insert(account.user);
    let response = next.run(request).await;
    // A client cannot keep either event stream open beyond session expiry.
    if response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|h| h == "text/event-stream")
    {
        let (parts, body) = response.into_parts();
        let stream = body.into_data_stream().take_until(async move {
            let reset = async {
                if let Some(mut live) = account.live {
                    let _ = live.changed().await;
                } else {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                _ = async {
                    match deadline {
                        Some(deadline) => tokio::time::sleep_until(deadline).await,
                        None => std::future::pending().await,
                    }
                } => (),
                _ = reset => (),
            }
        });
        return Response::from_parts(parts, Body::from_stream(stream));
    }
    response
}

#[cfg(test)]
mod tests;
