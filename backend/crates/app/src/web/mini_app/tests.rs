use super::*;
use crate::{DemoClock, NoModel, UserHost, UserStorage};
use reqwest::{Client, RequestBuilder};
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};

const TOKEN: &str = "123:synthetic_fixture";
const HOST: &str = "mini.example.test";
const ORIGIN: &str = "https://mini.example.test";
const NOW: u64 = 1_800_000_000;
const TARGET: &str = "m_1234567890abcdef1234567890abcdef_p_abcdef1234567890abcdef1234567890";

fn signed(token: &str, date: Option<&str>, user: Option<&str>, start: Option<&str>) -> String {
    // Synthetic Telegram fixture signer, independent of the production parser.
    let mut fields = vec![("signature", "fixture-_signature"), ("query_id", "q &+= ü")];
    fields.extend(date.map(|value| ("auth_date", value)));
    fields.extend(user.map(|value| ("user", value)));
    fields.extend(start.map(|value| ("start_param", value)));
    fields.sort_unstable();
    let check = fields
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n");
    let secret = hmac::sign(
        &hmac::Key::new(hmac::HMAC_SHA256, b"WebAppData"),
        token.as_bytes(),
    );
    let tag = hmac::sign(
        &hmac::Key::new(hmac::HMAC_SHA256, secret.as_ref()),
        check.as_bytes(),
    );
    let hash = tag
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join("");
    let mut url = reqwest::Url::parse("https://fixture.example/").unwrap();
    url.query_pairs_mut()
        .extend_pairs(fields.into_iter().rev())
        .append_pair("hash", &hash);
    url.query().unwrap().to_owned()
}

fn proof(id: u64, start: Option<&str>) -> String {
    signed(
        TOKEN,
        Some(&NOW.to_string()),
        Some(&format!(r#"{{"id":{id}}}"#,)),
        start,
    )
}

struct Fixture {
    _dir: tempfile::TempDir,
    server: tokio::task::JoinHandle<()>,
    now: Arc<AtomicU64>,
    client: Client,
    url: String,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let assets = dir.path().join("dist");
        std::fs::create_dir_all(assets.join("telegram/api")).unwrap();
        std::fs::write(assets.join("index.html"), "browser shell").unwrap();
        std::fs::write(assets.join("private.txt"), "browser-only fixture").unwrap();
        std::fs::write(assets.join("telegram/index.html"), "Telegram bootstrap").unwrap();
        std::fs::write(assets.join("telegram/static.js"), "// static fixture").unwrap();
        std::fs::write(assets.join("telegram/api/unknown"), "must not serve").unwrap();
        let provision = |id| {
            let clock = DemoClock::fixed_rfc3339("2000-01-01T00:00:00Z").unwrap();
            let storage =
                UserStorage::new(dir.path().join(format!("{id}.sqlite")), Arc::new(clock)).unwrap();
            MockUser::new(
                id,
                UserHost::open(&storage, Arc::new(NoModel), |_| Ok(())).unwrap(),
            )
        };
        let alice = provision("alice".into());
        let bob = provision("bob".into());
        let origin = PublicOrigin::parse(ORIGIN.into()).unwrap();
        let mut app = MiniApp::new(
            origin.clone(),
            TOKEN,
            [
                (1, alice.id.clone()),
                (2, bob.id.clone()),
                (3, "missing".into()),
            ]
            .into(),
        );
        let now = Arc::new(AtomicU64::new(NOW));
        app.wall_time = Arc::new({
            let now = now.clone();
            move || now.load(Ordering::Relaxed)
        });
        let web = super::super::build_router(
            alice.clone(),
            assets,
            Some(origin),
            Some(app),
            [(alice.id.clone(), alice), (bob.id.clone(), bob)].into(),
            None,
        );
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, web).await.unwrap() });
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        Self {
            _dir: dir,
            server,
            now,
            client,
            url,
        }
    }

    fn get(&self, path: &str) -> RequestBuilder {
        self.client
            .get(format!("{}{path}", self.url))
            .header(header::HOST, HOST)
    }

    fn post(&self, path: &str) -> RequestBuilder {
        self.client
            .post(format!("{}{path}", self.url))
            .header(header::HOST, HOST)
            .header(header::ORIGIN, ORIGIN)
    }

    fn exchange(&self, raw: &str) -> RequestBuilder {
        self.post("/telegram/session")
            .json(&json!({"init_data":raw}))
    }

    async fn login(&self, raw: &str, expected_target: Option<&str>) -> String {
        let response = self.exchange(raw).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::REFERRER_POLICY], "same-origin");
        let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
        for attr in [
            "Max-Age=3600",
            "Path=/telegram",
            "Secure",
            "HttpOnly",
            "SameSite=Lax",
        ] {
            assert!(cookie.split("; ").any(|item| item == attr));
        }
        assert!(!cookie.contains("Domain="));
        let cookie = cookie.split(';').next().unwrap().to_owned();
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap(),
            json!({"start_param":expected_target})
        );
        cookie
    }
}

#[tokio::test]
async fn http_rejects_invalid_init_data_and_unmapped_users() {
    let fixture = Fixture::new().await;
    let raw = proof(1, None);
    let missing_hash = raw.split_once("&hash=").unwrap().0;
    let date = NOW.to_string();
    let user = r#"{"id":1}"#;
    let cases = [
        ("missing hash", missing_hash.to_owned()),
        ("invalid hash", format!("{missing_hash}&hash=xyz")),
        ("tampered", raw.replace("%3A1", "%3A2")),
        (
            "tampered signature",
            raw.replace("fixture-_signature", "changed"),
        ),
        (
            "wrong bot",
            signed("777:fake", Some(&date), Some(user), None),
        ),
        (
            "stale",
            signed(
                TOKEN,
                Some(&(NOW - MAX_AGE - 1).to_string()),
                Some(user),
                None,
            ),
        ),
        (
            "future",
            signed(TOKEN, Some(&(NOW + 31).to_string()), Some(user), None),
        ),
        ("missing date", signed(TOKEN, None, Some(user), None)),
        (
            "invalid date",
            signed(TOKEN, Some("yesterday"), Some(user), None),
        ),
        ("malformed escape", raw.replace("%26", "%2G")),
        ("bad utf8", raw.replace("%26", "%FF")),
        (
            "newline",
            signed(TOKEN, Some(&date), Some(user), Some("line\nfeed")),
        ),
        ("no equals", format!("{raw}&missing")),
        ("decoded duplicate", format!("{raw}&u%73er=ignored")),
        ("oversize", "x".repeat(MAX_INIT_DATA + 1)),
        ("no user", signed(TOKEN, Some(&date), None, None)),
        (
            "invalid user",
            signed(TOKEN, Some(&date), Some("not JSON"), None),
        ),
        (
            "ambiguous user",
            signed(TOKEN, Some(&date), Some(r#"{"id":1,"id":2}"#), None),
        ),
        ("nonpositive id", proof(0, None)),
        ("unprovisioned", proof(3, None)),
        ("unallowed", proof(4, None)),
    ];
    for (label, raw) in cases {
        let response = fixture.exchange(&raw).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{label}");
        assert!(
            !response.headers().contains_key(header::SET_COOKIE),
            "{label}"
        );
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap(),
            json!({"error":"Telegram authentication required"}),
            "{label}"
        );
    }
}

#[tokio::test]
async fn http_routes_enforce_origin_cookie_and_identity_isolation() {
    let fixture = Fixture::new().await;
    for (path, body) in [
        ("/telegram", "Telegram bootstrap"),
        (
            "/telegram/?tgWebAppStartParam=unsigned",
            "Telegram bootstrap",
        ),
        ("/telegram/index.html", "Telegram bootstrap"),
        ("/telegram/static.js", "// static fixture"),
    ] {
        let response = fixture.get(path).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(
            response
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|value| value.to_str().ok()),
            Some("no-store"),
            "{path}"
        );
        assert_eq!(response.headers()[header::REFERRER_POLICY], "same-origin");
        assert_eq!(response.text().await.unwrap(), body);
    }
    assert_eq!(
        fixture
            .get("/telegram/private.txt")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    for path in [
        "/telegram/api",
        "/telegram/api/unknown",
        "/telegram/api/chat",
        "/telegram/api/chat/events",
        "/telegram/api/events",
        "/telegram/api/day",
        "/telegram/api/assistant-work",
    ] {
        let response = fixture
            .get(path)
            .header("Remote-User", "bob")
            .header("X-Forwarded-User", "bob")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
    assert_eq!(
        fixture
            .post("/telegram/api/chat")
            .json(&json!({"text":"denied"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let first = proof(1, Some(TARGET));
    let second = proof(2, None);
    let invalid_origin = |origin| {
        fixture
            .client
            .post(format!("{}/telegram/session", fixture.url))
            .header(header::HOST, HOST)
            .header(header::ORIGIN, origin)
            .json(&json!({"init_data":first}))
    };
    for origin in [
        "http://mini.example.test",
        "https://mini.example.test:8443",
        "null",
        "https://other.example.test",
    ] {
        assert_eq!(
            invalid_origin(origin).send().await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }
    for path in ["/api/chat", "/telegram/api/chat", "/telegram/"] {
        let req = fixture
            .client
            .get(format!("{}{path}", fixture.url))
            .header(header::HOST, "other.example.test")
            .header("Forwarded", "host=mini.example.test;proto=https")
            .header("X-Forwarded-Host", HOST)
            .header("X-Forwarded-Proto", "https");
        assert_eq!(req.send().await.unwrap().status(), StatusCode::FORBIDDEN);
    }
    assert_eq!(
        fixture
            .get("/api/chat")
            .header(header::ORIGIN, "http://mini.example.test")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let alice = fixture.login(&first, Some(TARGET)).await;
    let bob = fixture.login(&second, None).await;
    assert_ne!(alice, bob);
    assert_eq!(
        fixture.exchange(&first).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        fixture
            .exchange(&first)
            .header(header::COOKIE, &bob)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let retry = fixture
        .exchange(&first)
        .header(header::COOKIE, &alice)
        .send()
        .await
        .unwrap();
    assert_eq!(retry.status(), StatusCode::OK);
    assert!(!retry.headers().contains_key(header::SET_COOKIE));
    assert_eq!(
        fixture
            .get("/telegram/api/unknown")
            .header(header::COOKIE, &bob)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        fixture
            .get("/telegram/api/chat")
            .header(header::COOKIE, format!("{alice}; {bob}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        fixture
            .client
            .post(format!("{}/telegram/api/chat", fixture.url))
            .header(header::HOST, HOST)
            .header(header::COOKIE, &bob)
            .json(&json!({"text":"missing origin"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let sent = fixture
        .post("/telegram/api/chat?user=alice")
        .header(header::COOKIE, &bob)
        .header("Remote-User", "alice")
        .json(&json!({"text":"Bob only"}))
        .send()
        .await
        .unwrap();
    assert_eq!(sent.status(), StatusCode::CREATED);
    let message = sent.json::<serde_json::Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let path = format!("/telegram/api/chat/messages/{message}");
    assert_eq!(
        fixture
            .get(&path)
            .header(header::COOKIE, &bob)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        fixture
            .get(&path)
            .header(header::COOKIE, &alice)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let browser = fixture
        .get("/api/chat")
        .header(header::COOKIE, &bob)
        .send()
        .await
        .unwrap();
    assert_eq!(browser.status(), StatusCode::OK);
    assert!(!browser.text().await.unwrap().contains("Bob only"));
    let history = fixture
        .get("/telegram/api/chat")
        .header(header::COOKIE, &bob)
        .send()
        .await
        .unwrap();
    assert!(history.text().await.unwrap().contains("Bob only"));
    fixture.now.store(NOW + SESSION_TTL - 1, Ordering::Relaxed);
    let sse = fixture
        .get("/telegram/api/chat/events")
        .header(header::COOKIE, &bob)
        .send()
        .await
        .unwrap();
    assert_eq!(sse.status(), StatusCode::OK);
    assert_eq!(sse.headers()[header::CONTENT_TYPE], "text/event-stream");
    assert!(
        tokio::time::timeout(Duration::from_secs(3), sse.bytes())
            .await
            .unwrap()
            .is_ok()
    );
    fixture.now.store(NOW + SESSION_TTL, Ordering::Relaxed);
    assert_eq!(
        fixture
            .get("/telegram/api/chat")
            .header(header::COOKIE, &bob)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        fixture
            .exchange(&second)
            .header(header::COOKIE, &bob)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
}
