//! OAuth, token rotation and account routing adapted from nefor's ChatGPT
//! provider. See LICENSE-nefor-MIT and README.

use std::time::{Duration, Instant};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};

use super::store::Store;
use crate::{ThinkError, transport};

const AUTHORIZE: &str = "https://auth.openai.com/oauth/authorize";
pub(super) const TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
// Public OAuth client identifier (not a secret).
const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
pub(super) const ORIGINATOR: &str = "cynosure";
const REDIRECT: &str = "http://localhost:1455/auth/callback";
const SCOPE: &str = "openid profile email offline_access";
const CALLBACK_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Serialize, Deserialize)]
pub(super) struct Tokens {
    pub access_token: String,
    refresh_token: String,
    account_id: Option<String>,
}

impl Tokens {
    pub(super) fn headers(&self) -> Result<reqwest::header::HeaderMap, ThinkError> {
        use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue, USER_AGENT};
        let mut headers = HeaderMap::new();
        headers.insert(
            AUTHORIZATION,
            transport::bearer(&self.access_token).map_err(|_| ThinkError::AuthData)?,
        );
        if let Some(account) = &self.account_id {
            let mut value = HeaderValue::from_str(account).map_err(|_| ThinkError::AuthData)?;
            value.set_sensitive(true);
            headers.insert("chatgpt-account-id", value);
        }
        headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        headers.insert(
            USER_AGENT,
            HeaderValue::from_static(concat!("cynosure/", env!("CARGO_PKG_VERSION"))),
        );
        headers.insert("originator", HeaderValue::from_static(ORIGINATOR));
        Ok(headers)
    }

    pub(super) fn validate(&self) -> Result<(), ThinkError> {
        self.headers()?;
        if !valid_token(&self.refresh_token) {
            return Err(ThinkError::AuthData);
        }
        Ok(())
    }
}

fn valid_token(token: &str) -> bool {
    !token.is_empty() && token.bytes().all(|byte| byte.is_ascii_graphic())
}

#[derive(Deserialize)]
struct TokenReply {
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
}

impl TokenReply {
    fn merge(self, old: Option<Tokens>) -> Result<Tokens, ThinkError> {
        // Decode this unverified claim only as a routing hint from the token
        // endpoint. Authentication itself is enforced by the remote service.
        let account_id = match self.id_token {
            Some(id) => account_id(&id),
            None => account_id(&self.access_token).or_else(|| old.as_ref()?.account_id.clone()),
        };
        let refresh_token = self
            .refresh_token
            .or_else(|| old.map(|previous| previous.refresh_token))
            .ok_or(ThinkError::AuthData)?;
        let tokens = Tokens {
            access_token: self.access_token,
            refresh_token,
            account_id,
        };
        tokens.validate()?;
        Ok(tokens)
    }
}

fn account_id(jwt: &str) -> Option<String> {
    let payload = URL_SAFE_NO_PAD.decode(jwt.split('.').nth(1)?).ok()?;
    let claims: Json = serde_json::from_slice(&payload).ok()?;
    claims["https://api.openai.com/auth"]["chatgpt_account_id"]
        .as_str()
        .filter(|id| valid_token(id))
        .map(str::to_owned)
}

pub(super) async fn refresh(
    http: &Client,
    endpoint: &str,
    current: Tokens,
) -> Result<Tokens, ThinkError> {
    let reply = token_request(http.post(endpoint).json(&json!({
        "client_id": CLIENT_ID, "grant_type": "refresh_token", "refresh_token": current.refresh_token
    }))).await?;
    reply.merge(Some(current))
}

async fn token_request(post: reqwest::RequestBuilder) -> Result<TokenReply, ThinkError> {
    let (sse, body) = transport::read(post.timeout(Duration::from_secs(30)))
        .await
        .map_err(|error| match error {
            ThinkError::HttpStatus(code) => ThinkError::AuthStatus(code),
            other => other,
        })?;
    if sse {
        return Err(ThinkError::AuthData);
    }
    serde_json::from_slice(&body).map_err(|_| ThinkError::AuthData)
}

fn nonce<const N: usize>() -> Result<String, ThinkError> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| ThinkError::AuthLogin)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn authorize_url(challenge: &str, state: &str) -> Url {
    let mut url = Url::parse(AUTHORIZE).expect("fixed authorization URL");
    url.query_pairs_mut().extend_pairs([
        ("response_type", "code"),
        ("client_id", CLIENT_ID),
        ("redirect_uri", REDIRECT),
        ("scope", SCOPE),
        ("code_challenge", challenge),
        ("code_challenge_method", "S256"),
        ("id_token_add_organizations", "true"),
        ("codex_cli_simplified_flow", "true"),
        ("state", state),
        ("originator", ORIGINATOR),
    ]);
    url
}

/// Run interactive ChatGPT OAuth on a Tokio runtime. Show the authorization
/// URL only to the local operator (not in telemetry); never print the callback
/// URL or its code. Returns only after saving credentials. For a terminal
/// command, pass a closure that prints the URL and let the operator open it.
/// Do not expose this function as a network handler.
pub async fn chatgpt_login(show_url: impl FnOnce(&str)) -> Result<(), ThinkError> {
    let store = Store::app()?;
    // Validate storage before prompting the operator.
    let lock = store.lock()?;
    let http = transport::client()?;
    let server =
        tiny_http::Server::http("127.0.0.1:1455").map_err(|_| ThinkError::AuthCallbackBind)?;
    let verifier = nonce::<64>()?;
    let state = nonce::<32>()?;
    show_url(authorize_url(&challenge(&verifier), &state).as_str());
    let code =
        tokio::task::spawn_blocking(move || wait_for_callback(&server, &state, CALLBACK_TIMEOUT))
            .await
            .map_err(|_| ThinkError::AuthLogin)??;
    let response = token_request(http.post(TOKEN_URL).form(&[
        ("grant_type", "authorization_code"),
        ("code", &code),
        ("redirect_uri", REDIRECT),
        ("client_id", CLIENT_ID),
        ("code_verifier", &verifier),
    ]))
    .await?;
    lock.save(&response.merge(None)?)
}

fn wait_for_callback(
    server: &tiny_http::Server,
    state: &str,
    timeout: Duration,
) -> Result<String, ThinkError> {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ThinkError::AuthCallbackTimeout);
        }
        let Some(request) = server
            .recv_timeout(remaining)
            .map_err(|_| ThinkError::AuthLogin)?
        else {
            return Err(ThinkError::AuthCallbackTimeout);
        };
        let callback = if request.method() == &tiny_http::Method::Get {
            callback(request.url(), state)
        } else {
            None
        };
        let (status, text) = match &callback {
            Some(Ok(_)) => (
                200,
                "Authorization received. Return to the Cynosure terminal.",
            ),
            Some(Err(_)) => (
                400,
                "Authorization failed. Return to the Cynosure terminal.",
            ),
            None => (400, "Invalid callback."),
        };
        let _ = request.respond(
            tiny_http::Response::from_string(text)
                .with_status_code(status)
                .with_header(
                    tiny_http::Header::from_bytes("Cache-Control", "no-store")
                        .expect("static header"),
                )
                .with_header(
                    tiny_http::Header::from_bytes("Referrer-Policy", "no-referrer")
                        .expect("static header"),
                ),
        );
        if let Some(result) = callback {
            return result;
        }
    }
}

fn callback(target: &str, expected_state: &str) -> Option<Result<String, ThinkError>> {
    let ("/auth/callback", _) = target.split_once('?')? else {
        return None;
    };
    let url = Url::parse(&format!("http://localhost{target}")).ok()?;
    let mut state = None;
    let mut code = None;
    let mut denied = false;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "state" if state.is_none() => state = Some(value),
            "code" if code.is_none() => code = Some(value),
            "state" | "code" => return None,
            "error" => denied = true,
            _ => {}
        }
    }
    if state.as_deref() != Some(expected_state) {
        return None;
    }
    Some(match code {
        Some(code) if !denied && valid_token(&code) => Ok(code.into_owned()),
        _ => Err(ThinkError::AuthLogin),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_s256_matches_rfc7636() {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let url = authorize_url("example", "test-state");
        assert_eq!(url.host_str(), Some("auth.openai.com"));
        assert!(
            url.query_pairs()
                .any(|(k, v)| k == "redirect_uri" && v == REDIRECT)
        );
    }

    #[test]
    fn callback_rejects_unmatched_or_duplicate_state_and_redacts_denial() {
        for input in [
            "/other?state=st&code=a",
            "/auth/callback?state=wrong&code=a",
            "/auth/callback?state=st&state=other&code=a",
            "/auth/callback?state=st&code=a&code=b",
        ] {
            assert!(callback(input, "st").is_none());
        }
        assert_eq!(
            callback("/auth/callback?state=st&code=a%2Bb", "st"),
            Some(Ok("a+b".into()))
        );
        assert_eq!(
            callback(
                "/auth/callback?state=st&error=opaque&error_description=secret",
                "st"
            ),
            Some(Err(ThinkError::AuthLogin))
        );
    }
}
