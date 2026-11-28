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
    jury::{Invitation, State, model},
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
        meeting_protocol::Transcript::parse("fixture.txt", "00:00:01\nSynthetic transcript.")?,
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
    bot.poll(&state).await?;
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
    let usage = model::observer(state.database.clone(), "10".into(), 2);
    let invocation = InvocationRef {
        run: RunId("fixture".into()),
        invocation: InvocationId("step".into()),
    };
    usage.start(&invocation, "fixture")?;
    usage.start(&invocation, "fixture")?;
    bot.accept_update(&state, serde_json::from_value(update(10, 10, RESET))?)
        .await?;
    assert!(generation.changed().await.is_err());
    assert_eq!(history(10), seed);
    assert_eq!(history(11), second);
    assert_eq!(
        usage.start(&invocation, "fixture"),
        Err(ThinkError::HourlyLimit)
    );
    model::observer(state.database.clone(), "11".into(), 2).start(&invocation, "fixture")?;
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
