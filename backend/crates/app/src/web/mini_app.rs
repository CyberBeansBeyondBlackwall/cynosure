use std::{
    collections::HashMap,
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
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use tower_http::{services::ServeDir, set_header::SetResponseHeaderLayer};

use super::{MockUser, WebError, WebResult, access::PublicOrigin};
use crate::telegram::init_data::{self, MAX_AGE, MAX_INIT_DATA};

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
}

type Users = Arc<HashMap<String, MockUser>>;

struct Account {
    name: String,
    user: MockUser,
    live: Option<tokio::sync::watch::Receiver<()>>,
}

#[derive(Default)]
struct Store {
    redeemed: HashMap<[u8; 32], u64>,
    sessions: HashMap<String, Session>,
}

struct Session {
    telegram_id: u64,
    user: String,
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
        }
    }

    pub(super) fn enable_jury(&mut self, jury: Arc<crate::jury::State>) {
        self.jury = Some(jury);
    }

    fn account(&self, id: u64, users: &Users) -> WebResult<Option<Account>> {
        if let Some(mapped) = self.mapping.get(&id) {
            return Ok(users.get(mapped).cloned().map(|user| Account {
                name: mapped.clone(),
                user,
                live: None,
            }));
        }
        let Some(jury) = &self.jury else {
            return Ok(None);
        };
        Ok(jury
            .user(id)
            .map_err(|_| unavailable())?
            .map(|(user, live)| Account {
                name: format!("jury:{id}"),
                user,
                live: Some(live),
            }))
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
        Router::new()
            .route(
                "/session",
                post(exchange).layer(DefaultBodyLimit::max(MAX_INIT_DATA * 2)),
            )
            .with_state(state)
            .nest("/api", api)
            .fallback_service(ServeDir::new(assets))
            .layer(middleware::from_fn(move |req, next| {
                super::access::public_request(origin.clone(), req, next)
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

fn cookie(headers: &HeaderMap) -> Option<&str> {
    let mut found = None;
    for header in headers.get_all(header::COOKIE) {
        for pair in header.to_str().ok()?.split(';') {
            if let Some((_, value)) = pair.trim().split_once('=').filter(|(k, _)| *k == COOKIE) {
                if found.is_some()
                    || value.len() != 64
                    || !value.bytes().all(|c| c.is_ascii_hexdigit())
                {
                    return None;
                }
                found = Some(value);
            }
        }
    }
    found
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Exchange {
    init_data: String,
}

#[derive(Serialize)]
struct Launch {
    start_param: Option<String>,
}

async fn exchange(
    State((app, users)): State<(MiniApp, Users)>,
    headers: HeaderMap,
    json: Result<Json<Exchange>, JsonRejection>,
) -> WebResult<impl IntoResponse> {
    let Json(Exchange { init_data }) = json?;
    let now = (app.wall_time)();
    let proof = init_data::verify(&app.key, &init_data, now).ok_or_else(denied)?;
    let account = app.account(proof.telegram_id, &users)?.ok_or_else(denied)?;
    let mut store = app.store.lock().map_err(|_| unavailable())?;
    store.redeemed.retain(|_, expires| *expires >= now);
    store.sessions.retain(|_, session| session.expires > now);
    let mut response = Json(Launch {
        start_param: proof.start_param,
    })
    .into_response();
    if store.redeemed.contains_key(&proof.hash) {
        // Reload/retry only from the browser that already holds this session.
        let session = cookie(&headers)
            .and_then(|id| store.sessions.get(id))
            .ok_or_else(denied)?;
        if session.proof != proof.hash
            || session.user != account.name
            || session.telegram_id != proof.telegram_id
        {
            return Err(denied());
        }
        return Ok(response);
    }
    // Never evict a live redemption to admit another proof. Sessions and
    // replay records are independently bounded and deliberately process-local.
    if store.redeemed.len() >= CAPACITY || store.sessions.len() >= CAPACITY {
        return Err(unavailable());
    }
    let mut random = [0; 32];
    SystemRandom::new()
        .fill(&mut random)
        .map_err(|_| unavailable())?;
    use std::fmt::Write;
    let mut id = String::with_capacity(64);
    for byte in random {
        write!(id, "{byte:02x}").expect("write to string");
    }
    if store.sessions.contains_key(&id) {
        return Err(unavailable());
    }
    let set_cookie = format!(
        "{COOKIE}={id}; Max-Age={SESSION_TTL}; Path=/telegram; Secure; HttpOnly; SameSite=Lax"
    );
    if let Some(old) = cookie(&headers) {
        store.sessions.remove(old);
    }
    store
        .redeemed
        .insert(proof.hash, proof.auth_date.saturating_add(MAX_AGE));
    store.sessions.insert(
        id,
        Session {
            telegram_id: proof.telegram_id,
            user: account.name,
            expires: now.saturating_add(SESSION_TTL),
            proof: proof.hash,
        },
    );
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&set_cookie).expect("ASCII cookie"),
    );
    Ok(response)
}

async fn authenticate(
    (app, users): (MiniApp, Users),
    mut request: Request,
    next: Next,
) -> Response {
    let now = (app.wall_time)();
    let Some((id, name, remaining)) = cookie(request.headers()).and_then(|id| {
        let store = app.store.lock().ok()?;
        let session = store.sessions.get(id)?;
        let remaining = session
            .expires
            .checked_sub(now)
            .filter(|remaining| *remaining > 0)?;
        Some((session.telegram_id, session.user.clone(), remaining))
    }) else {
        return denied().into_response();
    };
    let account = match app.account(id, &users) {
        Ok(Some(account)) if account.name == name => account,
        Ok(_) => return denied().into_response(),
        Err(err) => return err.into_response(),
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(remaining);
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
                _ = tokio::time::sleep_until(deadline) => (),
                _ = reset => (),
            }
        });
        return Response::from_parts(parts, Body::from_stream(stream));
    }
    response
}

#[cfg(test)]
mod tests;
