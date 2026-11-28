use std::sync::{Arc, Mutex};

use axum::{Json, Router, routing::post};
use cynosure_contract::chat::*;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{net::TcpListener, task::JoinHandle};
use uuid::Uuid;

use super::*;

const ORIGIN: &str = "https://chat.example.invalid";

fn scratch() -> TempDir {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tmp");
    std::fs::create_dir_all(&root).unwrap();
    tempfile::tempdir_in(root).unwrap()
}

async fn mock(first_body: &'static str) -> (Bot, Arc<Mutex<Vec<Value>>>, JoinHandle<()>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let route = post({
        let requests = Arc::clone(&requests);
        move |Json(body): Json<Value>| async move {
            let mut requests = requests.lock().unwrap();
            requests.push(body);
            if requests.len() == 1 {
                first_body
            } else {
                r#"{"ok":true}"#
            }
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = Url::parse(&format!(
        "http://{}/sendMessage",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/sendMessage", route))
            .await
            .unwrap();
    });
    (Bot::mock(endpoint, 7), requests, task)
}

fn assistant(chat: &ChatStore, key: &str, notification: Option<&str>) -> ChatMessage {
    chat.publish(
        key,
        0,
        ChatBody::Assistant {
            text: plain("Synthetic web-only detail"),
        },
        notification.map(str::to_owned),
        &[],
    )
    .unwrap()
}

#[tokio::test]
async fn sends_only_opted_in_creations_and_keeps_independent_positions() {
    let scratch = scratch();
    let db = scratch.path().join("one.sqlite");
    let chat = ChatStore::open(&db).unwrap();
    assistant(&chat, "old", Some("Do not backfill"));
    let worker = Worker::open(&db, ORIGIN.into()).unwrap();
    let db2 = scratch.path().join("two.sqlite");
    let chat2 = ChatStore::open(&db2).unwrap();
    let worker2 = Worker::open(&db2, ORIGIN.into()).unwrap();

    assistant(&chat, "quiet", None);
    chat.send(
        0,
        ChatSend {
            scenario_revision: None,
            text: "Do not echo".into(),
            reply_to: None,
        },
    )
    .unwrap();
    let page = PageId(Uuid::new_v4());
    let notice = "Synthetic urgent decision: approve <test> & *literal*?";
    let message = chat
        .publish(
            "urgent",
            0,
            ChatBody::Decisions {
                pages: vec![DecisionPage {
                    id: page,
                    revision: 1,
                    kind: DecisionKind::DraftReview,
                    card: DecisionCard {
                        question: plain("Web-only question"),
                        extra: None,
                        draft: None,
                        yes_label: "Yes".into(),
                        no_label: "No".into(),
                        yes_outcome: None,
                        no_outcome: None,
                        yes_not_done: None,
                        no_not_done: None,
                    },
                    previous_drafts: vec![],
                    state: DecisionState::Pending,
                    undoable: false,
                    change_until: None,
                    respond_by: None,
                    receipt: None,
                    editable: None,
                    repeats: None,
                    requester_plural: None,
                }],
            },
            Some(notice.into()),
            &[],
        )
        .unwrap();
    chat.read(message.id).unwrap();
    // A mark-read update must be ignored even if it were tagged.
    let opened = Connection::open(&db).unwrap();
    opened.execute("UPDATE chat_event SET notification=(SELECT notification FROM chat_event WHERE seq=position AND id=?1) WHERE id=?1 AND seq<>position", [message.id.0.to_string()]).unwrap();
    let history_cursor = chat.history(None, 0).unwrap().cursor;

    let (bot, requests, server) = mock(r#"{"ok":true}"#).await;
    assert!(worker.poll(&bot).await.unwrap());
    assert!(!worker.poll(&bot).await.unwrap());
    assert_eq!(chat.history(None, 0).unwrap().cursor, history_cursor);
    let link = ChatLink {
        message: message.id,
        page: Some(page),
    };
    assert_eq!(chat.get(link).unwrap().unwrap().body.pages()[0].id, page);
    assert_eq!(
        requests.lock().unwrap().as_slice(),
        &[json!({
            "chat_id": 7,
            "text": format!("{notice}\n\n{ORIGIN}/?chat={}&page={}", message.id.0, page.0),
            "link_preview_options": { "is_disabled": true },
        })]
    );

    drop(worker);
    let offline = assistant(&chat, "later", Some("After restart"));
    let other = assistant(&chat2, "other", Some("Other synthetic user"));
    let resumed = Worker::open(&db, ORIGIN.into()).unwrap();
    assert!(resumed.poll(&bot).await.unwrap());
    assert!(worker2.poll(&bot).await.unwrap());
    let sent = requests.lock().unwrap();
    assert_eq!(sent.len(), 3);
    assert_eq!(
        sent[1]["text"],
        format!("After restart\n\n{ORIGIN}/?chat={}", offline.id.0)
    );
    assert_eq!(
        sent[2]["text"],
        format!("Other synthetic user\n\n{ORIGIN}/?chat={}", other.id.0)
    );
    server.abort();
}

#[tokio::test]
async fn lost_confirmation_does_not_resend_after_restart() {
    let scratch = scratch();
    let db = scratch.path().join("chat.sqlite");
    let chat = ChatStore::open(&db).unwrap();
    let worker = Worker::open(&db, ORIGIN.into()).unwrap();
    assistant(&chat, "ambiguous", Some("Attempt this once"));
    assistant(&chat, "next", Some("Continue after restart"));
    let (bot, requests, server) = mock("Unparseable reply with synthetic sensitive details").await;
    assert_eq!(
        worker.poll(&bot).await,
        Err("Telegram reply unreadable; not retried")
    );
    assert_eq!(requests.lock().unwrap().len(), 1);
    drop(worker);
    let resumed = Worker::open(&db, ORIGIN.into()).unwrap();
    assert!(resumed.poll(&bot).await.unwrap());
    assert!(!resumed.poll(&bot).await.unwrap());
    let sent = requests.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert!(
        sent[1]["text"]
            .as_str()
            .unwrap()
            .starts_with("Continue after restart\n")
    );
    server.abort();
}

#[test]
fn rejects_non_origins_and_does_not_create_a_missing_database() {
    assert_eq!(
        web_origin("https://chat.example.invalid:8443/").unwrap(),
        "https://chat.example.invalid:8443"
    );
    for bad in [
        "http://test.invalid",
        "https://test.invalid/.",
        "https:///test.invalid",
        "https://@test.invalid",
        "https://user:secret@test.invalid",
        "https://test.invalid?",
        "https://test.invalid#",
        "https://test.invalid\\",
        "https://test.invalid\n",
    ] {
        assert!(web_origin(bad).is_err());
    }
    for bad in [
        "123",
        "123:",
        "bot:synthetic",
        "123:synthetic/path",
        "123:synthetic?x",
    ] {
        assert!(!valid_token(bad));
    }
    let scratch = scratch();
    let db = scratch.path().join("missing.sqlite");
    assert!(Worker::open(&db, ORIGIN.into()).is_err());
    assert!(!db.exists());
}

#[test]
fn direct_mini_app_links_use_only_the_verified_chat_target() {
    use cynosure_contract::chat::{MessageId, PageId};
    let app = DirectMiniApp::new("example_bot".into(), "cynosure".into()).unwrap();
    let message = MessageId(uuid::Uuid::from_u128(1));
    let page = PageId(uuid::Uuid::from_u128(2));
    assert_eq!(
        app.link(ChatLink {
            message,
            page: None
        }),
        "https://t.me/example_bot/cynosure?startapp=m_00000000000000000000000000000001"
    );
    assert_eq!(
        app.link(ChatLink {
            message,
            page: Some(page)
        }),
        "https://t.me/example_bot/cynosure?startapp=m_00000000000000000000000000000001_p_00000000000000000000000000000002"
    );
    assert!(DirectMiniApp::new("example_bot/../".into(), "cynosure".into()).is_err());
    assert!(DirectMiniApp::new("example_bot".into(), "cynosure?foo".into()).is_err());
}
