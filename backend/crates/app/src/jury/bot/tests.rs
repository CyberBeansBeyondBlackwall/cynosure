use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    extract::{Path, State as AxumState},
    routing::post,
};
use cynosure_contract::{
    channel::{InvocationId, InvocationRef, RunId},
    chat::ChatSend,
};
use cynosure_llm_client::OpenAiThink;
use tokio::net::TcpListener;

use super::*;
use crate::{
    DemoClock, UserStorage, demo_starters,
    jury::{Invitation, State, invitations, usage},
};

const CODE: &str = "synthetic_jury";
const TEAM: &str = "synthetic_team";
const FRIENDS: &str = "synthetic_friends";

fn codes(expires: i64) -> Result<Vec<Invitation>> {
    [("jury", CODE), ("team", TEAM), ("friends", FRIENDS)]
        .into_iter()
        .map(|(label, code)| Invitation::new(label, code, expires))
        .collect()
}

#[test]
fn invitation_list_rejects_ambiguous_codes_and_enforces_moscow_cutoff() -> Result<()> {
    use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

    let cutoff = OffsetDateTime::parse("2026-12-16T00:00:00+03:00", &Rfc3339)?;
    let json = r#"[{"label":"jury","code":"synthetic_jury"}]"#;
    let configured = invitations(json, cutoff)?;
    assert!(configured[0].accepts(CODE, cutoff.unix_timestamp() - 1));
    assert!(!configured[0].accepts(CODE, cutoff.unix_timestamp()));
    assert!(invitations(json, cutoff + Duration::seconds(1)).is_err());
    assert!(invitations(
        r#"[{"label":"jury","code":"synthetic_jury"},{"label":"friends","code":"synthetic_jury"}]"#,
        cutoff,
    ).is_err());
    assert!(invitations(
        r#"[{"label":"jury","code":"synthetic_jury"},{"label":"jury","code":"synthetic_other"}]"#,
        cutoff,
    ).is_err());
    assert!(invitations("[]", cutoff)?.is_empty());
    Ok(())
}

const ORIGIN: &str = "https://example.test";

fn fixture(root: &std::path::Path) -> Result<State> {
    let snapshot = root.join("snapshot.sqlite");
    let storage =
        demo_starters::configure(UserStorage::new(&snapshot, Arc::new(DemoClock::System))?)?;
    let host = crate::UserHost::open_ingestion(
        &storage,
        Arc::new(OpenAiThink::new("http://127.0.0.1:1", "fixture", None)?),
        1,
    )?;
    host.chat.send(
        1,
        ChatSend {
            scenario_revision: None,
            text: "/день".into(),
            reply_to: None,
        },
    )?;
    drop(host);
    State::open(
        root.join("jury"),
        snapshot,
        PathBuf::from("/usr/bin/git"),
        OpenAiThink::new("http://127.0.0.1:1", "fixture", None)?,
        codes(now() + 600)?,
        meeting_protocol::MeetingPackage::parse(include_str!(
            "../../../tests/fixtures/meeting.json"
        ))?,
    )
}

fn update(update_id: i64, id: i64, text: &str) -> Value {
    json!({"update_id":update_id, "message": {
        "chat":{"id":id,"type":"private"}, "from":{"id":id,"is_bot":false}, "text":text
    }})
}

type Requests = Arc<Mutex<Vec<(String, Value)>>>;

fn assert_launcher(messages: &[(String, Value)], id: i64, text: &str) {
    let [(keyboard_method, keyboard), (inline_method, inline)] = messages else {
        panic!("expected two Telegram messages for the launcher");
    };
    assert_eq!(keyboard_method, "sendMessage");
    assert_eq!(inline_method, "sendMessage");
    assert_eq!(keyboard["chat_id"], id);
    assert_eq!(inline["chat_id"], id);
    assert_eq!(inline["text"], text);
    assert_eq!(
        keyboard["reply_markup"],
        json!({"resize_keyboard": true, "keyboard": [[{"text": RESET}, {"text": HELP}]]})
    );
    assert_eq!(
        inline["reply_markup"],
        json!({"inline_keyboard": [[{"text": OPEN, "web_app": {"url": format!("{ORIGIN}/telegram/")}}]]})
    );
}

async fn mock(
    AxumState(requests): AxumState<Requests>,
    Path(method): Path<String>,
    Json(request): Json<Value>,
) -> Json<Value> {
    let response = if method == "getUpdates" && request["offset"] == 0 {
        json!([
            update(1, 10, "wrong"),
            update(2, 10, CODE),
            update(3, 11, &format!("/start {TEAM}")),
            update(4, 12, "wrong"),
            update(5, 12, "wrong"),
            update(6, 12, "wrong"),
            update(7, 12, "wrong"),
            update(8, 12, "wrong"),
            update(9, 12, CODE),
            update(10, 13, "/start"),
            update(11, 13, FRIENDS),
            update(12, ADMIN, CODE),
        ])
    } else {
        json!({})
    };
    requests.lock().unwrap().push((method, request));
    Json(json!({"ok": true, "result": response}))
}

#[tokio::test]
async fn mocked_telegram_admits_each_label_and_only_resets_the_requested_copy() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let state = fixture(dir.path())?;
    let requests = Requests::default();
    let router = Router::new()
        .route("/{method}", post(mock))
        .with_state(requests.clone());
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let bot = Bot::new(
        Url::parse(&format!("http://{}/", listener.local_addr()?))?,
        ORIGIN,
    )?;
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let monitor = Usage::new(state.database.clone(), "fixture-key", "1")?;
    bot.poll(&state, &monitor).await?;
    assert_eq!(state.offset()?, 13);
    assert!(state.user(12)?.is_none());
    assert!(state.user(99)?.is_none());
    assert!(state.user(ADMIN as u64)?.is_none());
    {
        let requests = requests.lock().unwrap();
        let replies = &requests[1..];
        assert_eq!(replies.len(), 15);
        assert_eq!(replies[0].1["text"], "Доступ не предоставлен.");
        assert_launcher(&replies[1..3], 10, GUIDE);
        assert_launcher(&replies[3..5], 11, GUIDE);
        assert!(
            replies[5..10]
                .iter()
                .all(|(_, r)| r["text"] == replies[0].1["text"])
        );
        assert_eq!(replies[10].1["text"], GREETING);
        assert!(replies[10].1.get("reply_markup").is_none());
        assert_launcher(&replies[11..13], 13, GUIDE);
        assert_launcher(&replies[13..15], ADMIN, GUIDE);
    }

    let host = |id| {
        state
            .resolve(id, |reviewer| reviewer.host.clone())
            .unwrap()
            .unwrap()
    };
    let history = |id| host(id).chat.history(None, 10).unwrap().messages;
    let seed = history(10);
    assert_eq!(seed, history(11));
    assert_eq!(seed, history(13));
    assert_eq!(seed.len(), 2);
    assert!(host(10).workflow_rules(demo_starters::ACTOR).is_ok());
    assert!(host(11).workflow_rules(demo_starters::ACTOR).is_ok());
    for id in [10, 11] {
        host(id).chat.send(
            2,
            ChatSend {
                scenario_revision: None,
                text: "/задачи".into(),
                reply_to: None,
            },
        )?;
    }
    assert_ne!(history(10), history(11));
    let second = history(11);
    let (_, mut generation) = state.user(10)?.unwrap();
    let usage = usage::observer(state.database.clone(), "10".into());
    let invocation = InvocationRef {
        run: RunId("fixture".into()),
        invocation: InvocationId("step".into()),
    };
    for _ in 0..30 {
        usage.start(&invocation, "fixture")?;
    }
    bot.accept_update(
        &state,
        &monitor,
        serde_json::from_value(update(10, 10, RESET))?,
    )
    .await?;
    for text in ["/start", HELP] {
        bot.accept_update(
            &state,
            &monitor,
            serde_json::from_value(update(13, 10, text))?,
        )
        .await?;
    }
    {
        let requests = requests.lock().unwrap();
        assert_launcher(
            &requests[16..18],
            10,
            "Ваше демо сброшено до утра 10 декабря. Откройте Cynosure заново.",
        );
        assert_launcher(&requests[18..20], 10, GUIDE);
        assert_launcher(&requests[20..], 10, GUIDE);
    }
    assert!(generation.changed().await.is_err());
    assert_eq!(history(10), seed);
    assert_eq!(history(11), second);
    assert_eq!(history(13), seed);
    usage.start(&invocation, "fixture")?;
    usage::observer(state.database.clone(), "11".into()).start(&invocation, "fixture")?;
    for _ in 0..2 {
        assert!(matches!(
            bot.handle(&state, 10, PROTOCOL).await?,
            Some(Answer::Protocol)
        ));
    }
    let registry = crate::jury::connect(&state.database)?;
    for (id, label) in [(10, "jury"), (11, "team"), (13, "friends")] {
        let stored: String = registry.query_row(
            "SELECT label FROM reviewer_invitation WHERE telegram=?1",
            [id],
            |row| row.get(0),
        )?;
        assert_eq!(stored, label);
    }
    let copy = crate::jury::generation(&registry, 10)?.unwrap();
    let database = crate::jury::connect(&state.generations.join(copy.name).join("demo.sqlite"))?;
    assert_eq!(
        database.query_row("SELECT count(*) FROM meeting_package", [], |row| row
            .get::<_, i64>(0))?,
        1
    );
    drop(database);
    drop(state);
    let reopened = fixture(dir.path())?;
    assert!(reopened.user(10)?.is_some());
    assert!(reopened.user(11)?.is_some());
    server.abort();
    Ok(())
}

#[tokio::test]
async fn invitation_window_expires_and_revocation_preserves_admissions() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut state = fixture(dir.path())?;
    let now = now();
    for _ in 0..5 {
        assert!(matches!(state.admit(1, "wrong", now)?, Admission::Rejected));
    }
    assert!(matches!(
        state.admit(1, CODE, now + 599)?,
        Admission::Limited
    ));
    assert!(matches!(
        state.admit(1, CODE, now + 600)?,
        Admission::Rejected
    ));
    state.invitations = codes(now + 601)?;
    assert!(matches!(
        state.admit(1, CODE, now + 600)?,
        Admission::Accepted
    ));
    state.invitations.retain(|invite| invite.label != "jury");
    assert!(matches!(state.admit(2, CODE, now)?, Admission::Rejected));
    assert!(state.user(1)?.is_some());
    assert!(matches!(state.admit(2, TEAM, now)?, Admission::Accepted));
    Ok(())
}

#[tokio::test]
async fn mocked_openrouter_records_calls_and_only_admin_receives_usage() -> Result<()> {
    use axum::{http::StatusCode, response::IntoResponse, routing::get};
    use chrono::{Days, Duration};
    use chrono_tz::Europe::Moscow;
    use cynosure_contract::{
        think::{Effort, Think, ThinkRequest, ThinkSpec},
        types::{Type, Value as Typed},
    };
    use cynosure_llm_client::{ModelStep, Step, ToolMode};

    let dir = tempfile::tempdir()?;
    let state = fixture(dir.path())?;
    let requests = Requests::default();
    let replies = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let router = Router::new()
        .route("/{method}", post(mock))
        .route("/v1/key", get(|| async {
            Json(json!({"data":{"limit_remaining":0.75,"usage":12.3,"usage_daily":0.45}}))
        }))
        .route("/v1/chat/completions", post({
            let replies = replies.clone();
            move |Json(request): Json<Value>| {
                let replies = replies.clone();
                async move {
                    assert_eq!(request["stream"], false);
                    assert_eq!(request["model"], "openai/gpt-6.2-sol");
                    assert_eq!(request["reasoning"], json!({"effort":"medium"}));
                    if replies.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 3 {
                        return StatusCode::TOO_MANY_REQUESTS.into_response();
                    }
                    Json(json!({
                        "model":"fixture/actual",
                        "usage":{"prompt_tokens":90,"completion_tokens":12,"cost":0.023,
                            "completion_tokens_details":{"reasoning_tokens":2}},
                        "choices":[{"finish_reason":"stop","message":{"content":"{\"result\":\"answer\"}"}}]
                    })).into_response()
                }
            }
        }))
        .with_state(requests.clone());
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}", listener.local_addr()?);
    let bot = Bot::new(Url::parse(&url)?, ORIGIN)?;
    let provider = OpenAiThink::new(&format!("{url}/v1"), "openai/gpt-6.2-sol", Some("mock-key"))?
        .with_reasoning_effort(Effort::Medium);
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let monitor = Usage::new(state.database.clone(), "mock-key", "2, 1, 1")?;
    let request = ThinkRequest {
        assistant_name: None,
        invocation: InvocationRef {
            run: RunId("chat-reply/example-id".into()),
            invocation: InvocationId("answer".into()),
        },
        spec: ThinkSpec {
            task: "synthetic prompt".into(),
            inputs: Default::default(),
            response: Type::Text,
            effort: Some(Effort::Low),
        },
        inputs: Default::default(),
    };
    assert!(matches!(
        state.admit(123, CODE, now())?,
        Admission::Accepted
    ));
    let reviewer = provider
        .clone()
        .with_observer(usage::observer(state.database.clone(), "123".into()));
    let team = provider
        .clone()
        .with_observer(usage::observer(state.database.clone(), "Команда".into()));
    assert_eq!(
        reviewer.think(request.clone()).await?,
        Typed::Text("answer".into())
    );
    assert_eq!(
        reviewer.think(request.clone()).await?,
        Typed::Text("answer".into())
    );
    assert!(matches!(
        team.step(&request, &[], ToolMode::FinalOnly).await?,
        Step::Final(Typed::Text(_))
    ));
    assert!(team.think(request).await.is_err());
    assert_eq!(replies.load(std::sync::atomic::Ordering::SeqCst), 4);
    let db = crate::jury::connect(&state.database)?;
    let charged: (String, i64, i64, i64, f64) = db.query_row(
        "SELECT model, input_tokens, output_tokens, reasoning_tokens, cost FROM model_call WHERE actor='123'",
        [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
    )?;
    assert_eq!(charged, ("fixture/actual".into(), 90, 12, 2, 0.023));
    let today = wall_time().with_timezone(&Moscow).date_naive();
    let local = |days, hour| {
        (today + Days::new(days))
            .and_hms_opt(hour, 0, 0)
            .unwrap()
            .and_local_timezone(Moscow)
            .unwrap()
            .to_utc()
    };
    db.execute(
        "INSERT INTO model_call(actor,step,model,at,cost) VALUES ('yesterday-reviewer','meeting · protocol','fixture/actual',?1,0.006)",
        [local(1, 11).timestamp()],
    )?;

    let report_time = local(2, 9);
    monitor.poll(&provider, &bot, report_time).await?;
    monitor
        .poll(&provider, &bot, report_time + Duration::minutes(5))
        .await?;
    let restarted = Usage::new(state.database.clone(), "mock-key", "1, 2")?;
    restarted
        .poll(&provider, &bot, report_time + Duration::minutes(10))
        .await?;
    {
        let messages = requests.lock().unwrap();
        assert_eq!(messages.len(), 3);
        assert!(
            messages
                .iter()
                .all(|(method, payload)| method == "sendMessage" && payload["chat_id"] == ADMIN)
        );
        assert!(messages[0].1["text"].as_str().unwrap().contains("порог $2"));
        assert!(messages[1].1["text"].as_str().unwrap().contains("порог $1"));
        let summary = messages[2].1["text"].as_str().unwrap();
        assert!(summary.contains("yesterday-reviewer"));
        assert!(summary.contains("meeting · protocol"));
        assert!(summary.contains("$0.006000"));
    }

    for (event, user) in [(30, 123), (31, ADMIN)] {
        bot.accept_update(
            &state,
            &restarted,
            serde_json::from_value(update(event, user, "/usage"))?,
        )
        .await?;
    }
    {
        let messages = requests.lock().unwrap();
        assert_eq!(messages.len(), 4);
        let reply = &messages[3].1;
        assert_eq!(reply["chat_id"], ADMIN);
        let text = reply["text"].as_str().unwrap();
        for expected in [
            "$0.7500",
            "$12.300000",
            "$0.450000",
            "$0.069000",
            "$0.075000",
            "123",
            "yesterday-reviewer",
            "Всего по шагам",
            "Всего по кодам приглашения",
            "jury · $0.046000",
            "Без кода · $0.029000",
            "Команда",
            "chat-reply · answer",
            "fixture/actual",
            "Самые дорогие",
            "без цены: 1",
        ] {
            assert!(text.contains(expected), "missing {expected} in {text}");
        }
    }
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "stand smoke: use a fresh private state directory and allow one live OpenRouter call"]
async fn deployed_invites_and_model() -> Result<()> {
    use cynosure_contract::{
        think::{Think, ThinkRequest, ThinkSpec},
        types::Type,
    };

    let jury = crate::jury::Jury::from_env()?.ok_or("jury mode is required")?;
    let state = jury.state();
    let registry = crate::jury::connect(&state.database)?;
    let existing: i64 =
        registry.query_row("SELECT count(*) FROM reviewer", [], |row| row.get(0))?;
    assert_eq!(existing, 0, "use a fresh private state directory");

    let invites: Vec<crate::jury::InvitationConfig> = serde_json::from_slice(&std::fs::read(
        std::env::var_os("CYNOSURE_JURY_CODES_FILE").ok_or("missing invitation file")?,
    )?)
    .map_err(|_| "invalid invitation file")?;
    assert_eq!(invites.len(), 3);
    let requests = Requests::default();
    let router = Router::new()
        .route("/{method}", post(mock))
        .with_state(requests.clone());
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let bot = Bot::new(
        Url::parse(&format!("http://{}/", listener.local_addr()?))?,
        ORIGIN,
    )?;
    let _server = tokio::spawn(async move { axum::serve(listener, router).await });
    for (offset, label) in ["team", "jury", "friends"].into_iter().enumerate() {
        let id = i64::try_from(offset)? + 100;
        let invite = invites
            .iter()
            .find(|invite| invite.label == label)
            .ok_or("missing configured label")?;
        for text in ["/start", invite.code.as_str()] {
            bot.accept_update(
                &state,
                &jury.usage,
                serde_json::from_value(update(id, id, text))?,
            )
            .await?;
        }
        assert!(state.user(id.try_into()?)?.is_some());
        let saved: String = registry.query_row(
            "SELECT label FROM reviewer_invitation WHERE telegram=?1",
            [id],
            |row| row.get(0),
        )?;
        assert_eq!(saved, label);
    }
    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 9);
        for replies in requests.chunks_exact(3) {
            assert_eq!(replies[0].1["text"], GREETING);
            assert_launcher(
                &replies[1..],
                replies[0].1["chat_id"].as_i64().unwrap(),
                GUIDE,
            );
        }
    }
    let copies: i64 = registry.query_row(
        "SELECT count(DISTINCT generation) FROM reviewer",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(copies, 3);
    println!(
        "Bare /start and deployed invites verified through mocked Telegram for team, jury, friends"
    );

    jury.state
        .team_model()
        .think(ThinkRequest {
            assistant_name: None,
            invocation: InvocationRef {
                run: RunId("stand-smoke".into()),
                invocation: InvocationId("model-id".into()),
            },
            spec: ThinkSpec {
                task: "Return the text OK.".into(),
                inputs: Default::default(),
                response: Type::Text,
                effort: None,
            },
            inputs: Default::default(),
        })
        .await?;
    let (model, billed): (String, bool) = registry.query_row(
        "SELECT model, cost IS NOT NULL FROM model_call",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(model, "openai/gpt-6.2-sol");
    assert!(billed);
    println!("OpenRouter returned {model} for the stand adapter");
    Ok(())
}

#[tokio::test]
async fn reviewer_clock_follows_its_copy_through_chat_reset_and_reopen() -> Result<()> {
    use std::sync::atomic::{AtomicI64, Ordering::Relaxed};

    use cynosure_contract::{
        chat::{ChatBody, ChatHistory, ChatMessage},
        clock::Clock,
    };

    struct Wall(AtomicI64);
    impl Clock for Wall {
        fn now_ms(&self) -> i64 {
            self.0.load(Relaxed)
        }
    }

    let dir = tempfile::tempdir()?;
    let mut state = fixture(dir.path())?;
    let wall = Arc::new(Wall(AtomicI64::new(1_795_833_000_123)));
    state.wall_clock = wall.clone();
    let start = crate::demo_clock::START_MS;
    let morning = crate::chat::ChatStore::open(&state.snapshot)?.publish(
        "morning/test",
        start - 30 * 60_000,
        ChatBody::Morning {
            date: "2026-12-10".into(),
            time_zone: "Europe/Moscow".into(),
            pages: vec![],
            done: vec![],
            day: vec![],
            day_groups: vec![],
            summary: None,
        },
        None,
        &[],
    )?;

    let team_db = dir.path().canonicalize()?.join("team.sqlite");
    std::fs::copy(&state.snapshot, &team_db)?;
    crate::workflow_repo::copy_if_present(&state.snapshot, &team_db)?;
    let open_team = || state.open_team(UserStorage::new(&team_db, Arc::new(DemoClock::System))?);
    let team = open_team()?;
    assert_eq!(team.clock.now_ms(), start);

    let accept = |id| {
        assert!(matches!(
            state.admit(id, CODE, now()).unwrap(),
            Admission::Accepted
        ));
    };
    let clock = |id| {
        state
            .resolve(id, |reviewer| reviewer.host.clock.now_ms())
            .unwrap()
            .unwrap()
    };
    accept(1);
    assert_eq!(clock(1), start);
    wall.0.fetch_add(90_123, Relaxed);
    accept(2);
    assert_eq!(clock(1), start + 90_123);
    assert_eq!(clock(2), start);

    let user = state.user(1)?.unwrap().0;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}/api/chat", listener.local_addr()?);
    let server =
        tokio::spawn(
            async move { axum::serve(listener, crate::router(user, PathBuf::new())).await },
        );
    let sent: ChatMessage = reqwest::Client::new()
        .post(&url)
        .json(&ChatSend {
            scenario_revision: None,
            text: "Проверка часов".into(),
            reply_to: None,
        })
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(sent.at_ms, (start + 90_123).to_string());
    let response = reqwest::get(&url).await?.error_for_status()?;
    assert_eq!(response.headers()["x-cynosure-now-ms"], sent.at_ms);
    let history: ChatHistory = response.json().await?;
    let [published, sent_again] = &history.messages[history.messages.len() - 2..] else {
        unreachable!()
    };
    assert_eq!(published, &morning);
    assert_eq!(sent_again.id, sent.id);
    assert!(published.at_ms.parse::<i64>()? < sent_again.at_ms.parse::<i64>()?);
    server.abort();

    wall.0.fetch_add(86_400_000, Relaxed);
    assert_eq!(clock(2), start + 86_400_000);
    assert!(state.reset(1)?);
    assert_eq!(clock(1), start);
    assert_eq!(clock(2), start + 86_400_000);
    state.active.lock().unwrap().clear();
    wall.0.fetch_add(123, Relaxed);
    assert_eq!(clock(1), start + 123);
    assert_eq!(clock(2), start + 86_400_123);
    let team_time = team.clock.now_ms();
    assert_eq!(team_time, start + 86_490_246);
    drop(team);
    assert_eq!(open_team()?.clock.now_ms(), team_time);
    Ok(())
}

fn sign_launch(token: &str, id: i64) -> String {
    use ring::hmac;
    let date = now().to_string();
    let user = json!({"id": id}).to_string();
    let data = format!("auth_date={date}\nquery_id=fixture-launch\nuser={user}");
    let hash = hmac::sign(&crate::telegram::init_data::key(token), data.as_bytes());
    let hash: String = hash
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let mut proof = Url::parse(ORIGIN).unwrap();
    proof
        .query_pairs_mut()
        .append_pair("auth_date", &date)
        .append_pair("query_id", "fixture-launch")
        .append_pair("user", &user)
        .append_pair("hash", &hash);
    proof.query().unwrap().into()
}

#[tokio::test(flavor = "multi_thread")]
async fn mapped_telegram_reset_switches_the_shared_team_workspace_before_confirming() -> Result<()>
{
    use axum::http::{StatusCode, header};
    use cynosure_contract::chat::{ChatBody, ChatHistory};

    const MAPPED: i64 = 321;
    const TOKEN: &str = "123:synthetic_fixture";
    const MARKER: &str = "Проверка сброса";
    let dir = tempfile::tempdir()?;
    let mut state = fixture(dir.path())?;
    state.wall_clock = Arc::new(DemoClock::fixed_rfc3339("2026-11-28T09:00:00Z")?);
    let start = crate::demo_clock::START_MS;
    let seed = crate::chat::ChatStore::open(&state.snapshot)?.publish(
        "morning/reset-fixture",
        start - 30 * 60_000,
        ChatBody::Morning {
            date: "2026-12-10".into(),
            time_zone: "Europe/Moscow".into(),
            pages: vec![],
            done: vec![],
            day: vec![],
            day_groups: vec![],
            summary: None,
        },
        None,
        &[],
    )?;
    let team_db = dir.path().join("team.sqlite");
    std::fs::copy(&state.snapshot, &team_db)?;
    crate::workflow_repo::copy_if_present(&state.snapshot, &team_db)?;
    let storage = || UserStorage::new(&team_db, Arc::new(DemoClock::System));
    let team = || crate::jury::Team {
        user: demo_starters::ACTOR.into(),
        zone: "Europe/Moscow".into(),
        chat_replies: false,
    };
    let host = state.start_team(storage()?, team())?;
    let state = Arc::new(state);
    let browser = crate::MockUser::new(demo_starters::ACTOR.into(), host);
    let app = crate::web::jury_fixture_router(
        state.clone(),
        browser,
        PathBuf::new(),
        ORIGIN.into(),
        TOKEN,
        MAPPED as u64,
    )?;
    let requests = Requests::default();
    let app = app.route(
        "/fake-bot/{method}",
        post(mock).with_state(requests.clone()),
    );
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let bot = Bot::new(Url::parse(&format!("{url}/fake-bot/"))?, ORIGIN)?;
    let usage = Usage::new(state.database.clone(), "fixture-key", "1")?;
    let client = Client::new();
    bot.accept_update(
        &state,
        &usage,
        serde_json::from_value(update(1, MAPPED, "/start"))?,
    )
    .await?;
    let session_path = {
        let requests = requests.lock().unwrap();
        assert_launcher(&requests, MAPPED, GUIDE);
        let launch = requests[1].1["reply_markup"]["inline_keyboard"][0][0]["web_app"]["url"]
            .as_str()
            .unwrap();
        format!("{}session", Url::parse(launch)?.path())
    };
    let proof = sign_launch(TOKEN, MAPPED);
    let exchange = || {
        client
            .post(format!("{url}{session_path}"))
            .header(header::HOST, "example.test")
            .header(header::ORIGIN, ORIGIN)
            .json(&json!({"init_data":proof}))
    };
    let read = |path: &str| {
        client
            .get(format!("{url}{path}"))
            .header(header::HOST, "example.test")
    };
    let response = exchange().send().await?.error_for_status()?;
    let cookie = response.headers()[header::SET_COOKIE]
        .to_str()?
        .split(';')
        .next()
        .unwrap();
    let mini = || read("/telegram/api/chat").header(header::COOKIE, cookie);
    let old_scope =
        mini().send().await?.error_for_status()?.headers()["x-cynosure-outbox-scope"].clone();
    let send = || {
        client
            .post(format!("{url}/telegram/api/chat"))
            .header(header::HOST, "example.test")
            .header(header::ORIGIN, ORIGIN)
            .header(header::COOKIE, cookie)
            .header("x-cynosure-outbox-scope", old_scope.clone())
            .json(&json!({"text": MARKER, "reply_to": null, "scenario_revision": null}))
    };
    send().send().await?.error_for_status()?;
    let initial: ChatHistory = read("/api/chat")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(
        initial
            .messages
            .iter()
            .any(|message| matches!(&message.body, ChatBody::User { text, .. } if text == MARKER))
    );
    let mut events = read("/telegram/api/chat/events")
        .header(header::COOKIE, cookie)
        .send()
        .await?
        .error_for_status()?
        .bytes_stream();
    assert!(futures_util::StreamExt::next(&mut events).await.is_some());

    bot.accept_update(
        &state,
        &usage,
        serde_json::from_value(update(2, MAPPED, RESET))?,
    )
    .await?;
    {
        let requests = requests.lock().unwrap();
        assert_launcher(
            &requests[2..],
            MAPPED,
            "Ваше демо сброшено до утра 10 декабря. Откройте Cynosure заново.",
        );
    }
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while futures_util::StreamExt::next(&mut events).await.is_some() {}
    })
    .await?;
    let old = mini().send().await?;
    assert_eq!(old.status(), StatusCode::PRECONDITION_FAILED);
    assert_eq!(old.headers()["x-cynosure-retired-outbox-scope"], old_scope);
    assert_eq!(exchange().send().await?.status(), StatusCode::UNAUTHORIZED);
    let reopened = exchange()
        .header(header::COOKIE, cookie)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        reopened.headers()["x-cynosure-retired-outbox-scope"],
        old_scope
    );
    assert_eq!(
        send().send().await?.status(),
        StatusCode::PRECONDITION_FAILED
    );

    let fresh = mini().send().await?.error_for_status()?;
    let fresh_scope = fresh.headers()["x-cynosure-outbox-scope"].clone();
    assert_ne!(fresh_scope, old_scope);
    assert_eq!(fresh.headers()["x-cynosure-now-ms"], start.to_string());
    let fresh: ChatHistory = fresh.json().await?;
    assert!(fresh.messages.contains(&seed));
    assert!(
        !fresh
            .messages
            .iter()
            .any(|message| matches!(&message.body, ChatBody::User { text, .. } if text == MARKER))
    );
    let browser = read("/api/chat").send().await?.error_for_status()?;
    assert_eq!(browser.headers()["x-cynosure-outbox-scope"], fresh_scope);
    assert_eq!(
        browser.json::<ChatHistory>().await?.messages,
        fresh.messages
    );

    server.abort();
    let _ = server.await;
    drop(state);
    let restarted = State::open(
        dir.path().join("jury"),
        dir.path().join("snapshot.sqlite"),
        "/usr/bin/git".into(),
        OpenAiThink::new("http://127.0.0.1:1", "fixture", None)?,
        vec![],
        meeting_protocol::MeetingPackage::parse(include_str!(
            "../../../tests/fixtures/meeting.json"
        ))?,
    )?;
    let host = restarted.start_team(storage()?, team())?;
    assert_eq!(host.chat.history(None, 10)?.messages, fresh.messages);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invited_copy_approves_a_meeting_and_alone_receives_its_silent_result() -> Result<()> {
    use axum::http::StatusCode;
    use cynosure_contract::{
        ContractFuture,
        chat::{ChatAnswer, ChatBody, ChatDecision, ChatPageRevision, TextPart},
        think::{Think, ThinkRequest},
        types::Value as AnswerValue,
    };

    const LINK: &str = "https://telemost.yandex.ru/j/1000000000";
    const TOKEN: &str = "synthetic-meeting-worker-token-long-enough";
    const NOTICE: &str = "Встреча закончилась, в записи не было речи.";
    struct Script(Mutex<std::collections::VecDeque<(&'static str, String)>>);

    impl Think for Script {
        fn think(&self, _: ThinkRequest) -> ContractFuture<'_, AnswerValue> {
            let (kind, value) = self
                .0
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected model call");
            Box::pin(async move {
                Ok(AnswerValue::Record(
                    [
                        ("kind".into(), AnswerValue::Text(kind.into())),
                        ("value".into(), AnswerValue::Text(value)),
                    ]
                    .into(),
                ))
            })
        }
    }

    let dir = tempfile::tempdir()?;
    let mut state = fixture(dir.path())?;
    let queue = dir.path().join("queue.sqlite");
    state.meeting_queue = Some(queue.clone());

    for id in [10, 11] {
        assert!(matches!(
            state.admit(id, CODE, now())?,
            crate::jury::Admission::Accepted
        ));
        // Run the scheduler and collector as usual, but supply a scripted chat reply.
        let chat_worker = state
            .active
            .lock()
            .unwrap()
            .get_mut(&id)
            .unwrap()
            .workers
            .pop()
            .unwrap();
        chat_worker.abort();
        let _ = chat_worker.await;
    }
    let host = state
        .resolve(10, |workspace| workspace.host.clone())?
        .unwrap();
    let other = state
        .resolve(11, |workspace| workspace.host.clone())?
        .unwrap();
    let registry = crate::jury::connect(&state.database)?;
    let copy = crate::jury::generation(&registry, 10)?.unwrap();
    let other_copy = crate::jury::generation(&registry, 11)?.unwrap();

    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let origin = format!("http://{}/worker/meetings", listener.local_addr()?);
    let router = meeting_protocol::worker_routes(&queue, TOKEN)?;
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let client = reqwest::Client::new();
    let claim = || {
        client
            .post(format!("{origin}/claim"))
            .bearer_auth(TOKEN)
            .send()
    };

    let request = host
        .chat
        .send(
            host.clock.now_ms(),
            ChatSend {
                scenario_revision: None,
                text: format!("Подключись сейчас по ссылке {LINK} и расскажи суть."),
                reply_to: None,
            },
        )?
        .unwrap();
    let script = Script(Mutex::new(
        [
            ("workflow", String::new()),
            (
                "tool",
                json!({
                    "op": "workflow_write",
                    "meeting": {"delay_minutes": 0, "link": LINK, "title": "План наблюдений"},
                    "titles": {"join": "Подключаюсь", "wait": "Жду конца встречи",
                        "store": "Сохраняю запись", "gist": "Выделяю суть", "notify": "Пишу в чат"},
                })
                .to_string(),
            ),
            ("tool", r#"{"op":"workflow_try"}"#.into()),
            ("tool", r#"{"op":"workflow_propose"}"#.into()),
        ]
        .into(),
    ));
    assert!(crate::chat::step_replies(&host, &script).await?);
    assert!(script.0.lock().unwrap().is_empty());
    let proposal = host
        .chat
        .history(None, 20)?
        .messages
        .into_iter()
        .find(|message| {
            message
                .reply_to
                .is_some_and(|link| link.message == request.id)
        })
        .ok_or("missing meeting proposal")?;
    let [page] = proposal.body.pages() else {
        panic!("expected a proposal page")
    };
    assert_eq!(claim().await?.status(), StatusCode::NO_CONTENT);
    assert!(
        host.decide_workflow(
            demo_starters::ACTOR,
            ChatDecision {
                target: ChatPageRevision {
                    message: proposal.id,
                    page: page.id,
                    revision: page.revision
                },
                answer: ChatAnswer::Yes,
            }
        )
        .await?
    );

    let claimed: Value = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let response = claim().await?.error_for_status()?;
            if response.status() == StatusCode::OK {
                return response.json().await;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await??;
    let job = claimed["job"]["meeting_id"].as_str().unwrap();
    let owner: String = crate::jury::connect(&queue)?.query_row(
        "SELECT copy_id FROM meeting_capture WHERE id=?1",
        [job],
        |row| row.get(0),
    )?;
    assert_eq!(owner, copy.name);
    assert_eq!(claim().await?.status(), StatusCode::NO_CONTENT);

    let mut package: Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/meeting.json"))?;
    package["meeting_id"] = json!(job);
    package["no_speech"] = json!(true);
    package["segments"] = json!([]);
    assert_eq!(
        client
            .post(format!("{origin}/{job}/package"))
            .bearer_auth(TOKEN)
            .header("x-meeting-lease", claimed["lease"].as_str().unwrap())
            .json(&package)
            .send()
            .await?
            .status(),
        StatusCode::NO_CONTENT
    );

    let count_notice = |host: &crate::UserHost| -> Result<usize> {
        Ok(host
            .chat
            .history(None, 20)?
            .messages
            .into_iter()
            .filter(|message| {
                matches!(&message.body, ChatBody::Assistant { text } if
                matches!(text.as_slice(), [TextPart::Text { text }] if text == NOTICE))
            })
            .count())
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while count_notice(&host)? == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    })
    .await??;
    assert_eq!(count_notice(&host)?, 1);
    assert_eq!(count_notice(&other)?, 0);
    for (generation, expected) in [(copy, 1), (other_copy, 0)] {
        let database = crate::jury::connect(&state.copy_database(&generation))?;
        let count: i64 = database.query_row(
            "SELECT count(*) FROM meeting_package WHERE meeting_id=?1",
            [job],
            |row| row.get(0),
        )?;
        assert_eq!(count, expected);
    }
    server.abort();
    Ok(())
}
