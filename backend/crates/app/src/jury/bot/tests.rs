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
use cynosure_llm_client::{OpenAiThink, ThinkError};
use tokio::net::TcpListener;

use super::*;
use crate::{
    DemoClock, UserStorage, demo_starters,
    jury::{Invitation, State, usage},
};

const CODE: &str = "synthetic_invitation";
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
        2,
        Some(Invitation::new(CODE, now() + 600)?),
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

async fn mock(
    AxumState(requests): AxumState<Requests>,
    Path(method): Path<String>,
    Json(request): Json<Value>,
) -> Json<Value> {
    let response = if method == "getUpdates" && request["offset"] == 0 {
        json!([
            update(1, 10, "wrong"),
            update(2, 10, CODE),
            update(3, 11, &format!("/start {CODE}")),
            update(4, 12, "wrong"),
            update(5, 12, "wrong"),
            update(6, 12, "wrong"),
            update(7, 12, "wrong"),
            update(8, 12, "wrong"),
            update(9, 12, CODE),
        ])
    } else {
        json!({})
    };
    requests.lock().unwrap().push((method, request));
    Json(json!({"ok": true, "result": response}))
}

#[tokio::test]
async fn mocked_telegram_admits_two_reviewers_and_only_resets_the_requested_copy() -> Result<()> {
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
    assert_eq!(state.offset()?, 10);
    assert!(state.user(12)?.is_none());
    assert!(state.user(99)?.is_none());
    {
        let requests = requests.lock().unwrap();
        let replies = &requests[1..];
        assert_eq!(replies.len(), 8);
        assert_eq!(replies[0].1["text"], "Доступ не предоставлен.");
        for (_, welcome) in &replies[1..=2] {
            assert_eq!(welcome["text"], GUIDE);
            let keys = &welcome["reply_markup"]["keyboard"];
            assert_eq!(keys[0][0]["text"], "Открыть Cynosure");
            assert_eq!(keys[0][0]["web_app"]["url"], format!("{ORIGIN}/telegram/"));
            assert_eq!(keys[1][0]["text"], RESET);
            assert_eq!(keys[1][1]["text"], HELP);
        }
        assert!(
            replies[3..]
                .iter()
                .all(|(_, r)| r["text"] == replies[0].1["text"])
        );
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
    assert_eq!(seed.len(), 2);
    assert!(host(10).workflow_rules(demo_starters::ACTOR).is_ok());
    assert!(host(11).workflow_rules(demo_starters::ACTOR).is_ok());
    for id in [10, 11] {
        host(id).chat.send(
            2,
            ChatSend {
                text: "/задачи".into(),
                reply_to: None,
            },
        )?;
    }
    assert_ne!(history(10), history(11));
    let second = history(11);
    let (_, mut generation) = state.user(10)?.unwrap();
    let usage = usage::observer(state.database.clone(), "10".into(), 2);
    let invocation = InvocationRef {
        run: RunId("fixture".into()),
        invocation: InvocationId("step".into()),
    };
    usage.start(&invocation, "fixture")?;
    usage.start(&invocation, "fixture")?;
    bot.accept_update(
        &state,
        &monitor,
        serde_json::from_value(update(10, 10, RESET))?,
    )
    .await?;
    assert!(generation.changed().await.is_err());
    assert_eq!(history(10), seed);
    assert_eq!(history(11), second);
    assert_eq!(
        usage.start(&invocation, "fixture"),
        Err(ThinkError::HourlyLimit)
    );
    usage::observer(state.database.clone(), "11".into(), 2).start(&invocation, "fixture")?;
    for _ in 0..2 {
        assert!(matches!(
            bot.handle(&state, 10, PROTOCOL).await?,
            Some(Answer::Protocol)
        ));
    }
    let registry = crate::jury::connect(&state.database)?;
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
    state.invitation = Some(Invitation::new(CODE, now + 601)?);
    assert!(matches!(
        state.admit(1, CODE, now + 600)?,
        Admission::Accepted
    ));
    state.invitation = None;
    assert!(matches!(state.admit(2, CODE, now)?, Admission::Rejected));
    assert!(state.user(1)?.is_some());
    Ok(())
}

#[tokio::test]
async fn mocked_openrouter_records_calls_and_only_admin_receives_usage() -> Result<()> {
    use axum::{http::StatusCode, response::IntoResponse, routing::get};
    use chrono::{Days, Duration};
    use chrono_tz::Europe::Moscow;
    use cynosure_contract::{
        think::{Think, ThinkRequest, ThinkSpec},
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
                    assert_eq!(request["model"], "fixture/default");
                    if replies.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 2 {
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
    let provider = OpenAiThink::new(&format!("{url}/v1"), "fixture/default", Some("mock-key"))?;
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
            effort: None,
        },
        inputs: Default::default(),
    };
    let reviewer =
        provider
            .clone()
            .with_observer(usage::observer(state.database.clone(), "123".into(), 1));
    let team = provider.clone().with_observer(usage::observer(
        state.database.clone(),
        "Команда".into(),
        5,
    ));
    assert_eq!(
        reviewer.think(request.clone()).await?,
        Typed::Text("answer".into())
    );
    assert_eq!(
        reviewer
            .think(request.clone())
            .await
            .unwrap_err()
            .downcast_ref::<ThinkError>(),
        Some(&ThinkError::HourlyLimit)
    );
    assert!(matches!(
        team.step(&request, &[], ToolMode::FinalOnly).await?,
        Step::Final(Typed::Text(_))
    ));
    assert!(team.think(request).await.is_err());
    assert_eq!(replies.load(std::sync::atomic::Ordering::SeqCst), 3);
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
            "$0.046000",
            "$0.052000",
            "123",
            "yesterday-reviewer",
            "Всего по шагам",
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
