use std::{net::Ipv4Addr, path::PathBuf, sync::Arc, time::Duration};

use cynosure_app::{DemoClock, MockUser, NoModel, UserHost, UserStorage, api, router};
use cynosure_contract::{
    channel::RunId,
    flow::{Flow, Node, Trigger},
    plugin::NodeKey,
    slot::{Slot, SlotChange},
    types::Value,
};
use cynosure_flow_executor::{Start, Status};
use reqwest::{Client, Response, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::json;
use tempfile::{TempDir, tempdir_in};
use tokio::{net::TcpListener, task::JoinHandle, time::timeout};

fn scratch() -> TempDir {
    let scratch = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../tmp");
    std::fs::create_dir_all(&scratch).unwrap();
    tempdir_in(scratch).unwrap()
}

struct Server {
    url: String,
    http: Client,
    worker: JoinHandle<()>,
    server: JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.server.abort();
        self.worker.abort();
    }
}
impl Server {
    async fn start(host: Arc<UserHost>, assets: PathBuf) -> Self {
        Self::start_as("synthetic-user", host, assets).await
    }
    async fn start_as(id: &str, host: Arc<UserHost>, assets: PathBuf) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let user = MockUser::new(id.into(), host.clone());
        Self {
            url,
            http: Client::builder().no_proxy().build().unwrap(),
            worker: tokio::spawn(async move { host.drive().await }),
            server: tokio::spawn(async move {
                axum::serve(listener, router(user, assets)).await.unwrap()
            }),
        }
    }
    async fn get(&self, path: &str) -> Response {
        self.http
            .get(format!("{}{path}", self.url))
            .send()
            .await
            .unwrap()
    }
    async fn post(&self, path: &str, body: &serde_json::Value) -> Response {
        self.http
            .post(format!("{}{path}", self.url))
            .json(body)
            .send()
            .await
            .unwrap()
    }
    async fn events(&self, after: Option<&str>) -> EventStream {
        self.stream("/api/events", after).await
    }
    async fn stream(&self, path: &str, after: Option<&str>) -> EventStream {
        let mut req = self.http.get(format!("{}{path}", self.url));
        if let Some(after) = after {
            req = req.header("Last-Event-ID", after);
        }
        let response = req.send().await.unwrap().error_for_status().unwrap();
        assert_eq!(response.headers()["content-type"], "text/event-stream");
        EventStream {
            response,
            buffer: vec![],
        }
    }
}

struct EventStream {
    response: Response,
    buffer: Vec<u8>,
}
impl EventStream {
    async fn until<T: DeserializeOwned>(&mut self, name: &str, filter: impl Fn(&T) -> bool) -> T {
        timeout(Duration::from_secs(5), async {
            loop {
                if let Some(end) = self.buffer.windows(2).position(|w| w == b"\n\n") {
                    let event: Vec<_> = self.buffer.drain(..end + 2).collect();
                    let frame = std::str::from_utf8(&event).unwrap();
                    if frame
                        .lines()
                        .any(|line| line.strip_prefix("event: ") == Some(name))
                    {
                        let data = frame
                            .lines()
                            .find_map(|line| line.strip_prefix("data: "))
                            .unwrap();
                        let value = serde_json::from_str(data).unwrap();
                        if filter(&value) {
                            return value;
                        }
                    }
                } else {
                    self.buffer.extend_from_slice(
                        &self.response.chunk().await.unwrap().expect("SSE ended"),
                    );
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {name}"))
    }
}

#[derive(Default)]
struct ManualClock(std::sync::atomic::AtomicI64);
impl cynosure_contract::clock::Clock for ManualClock {
    fn now_ms(&self) -> i64 {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}
impl ManualClock {
    fn set(&self, at: i64) {
        self.0.store(at, std::sync::atomic::Ordering::SeqCst);
    }
}

fn storage(dir: &TempDir, db: &str) -> UserStorage {
    UserStorage::new(
        dir.path().join(db),
        Arc::new(DemoClock::fixed_rfc3339("2026-12-08T12:00:00+03:00").unwrap()),
    )
    .unwrap()
}
fn open(storage: &UserStorage) -> Arc<UserHost> {
    UserHost::open(storage, Arc::new(NoModel), |_| Ok(())).unwrap()
}

#[tokio::test]
async fn assistant_name_is_validated_and_persists_for_the_selected_user() {
    let dir = scratch();
    let alice_db = storage(&dir, "alice.sqlite");
    let route = "/api/assistant-name";
    let get_name = |server: &Server| {
        let url = format!("{}{route}", server.url);
        let http = server.http.clone();
        async move {
            http.get(url)
                .send()
                .await
                .unwrap()
                .json::<serde_json::Value>()
                .await
                .unwrap()
        }
    };
    let alice = Server::start_as("alice", open(&alice_db), dir.path().into()).await;
    assert_eq!(get_name(&alice).await, json!({ "name": "Сайя" }));
    assert_eq!(
        alice
            .post(route, &json!({ "name": "Сайя\nЛада" }))
            .await
            .status(),
        StatusCode::BAD_REQUEST,
    );
    let saved = alice.post(route, &json!({ "name": "  Лада  " })).await;
    assert_eq!(
        saved.json::<serde_json::Value>().await.unwrap(),
        json!({ "name": "Лада" })
    );
    drop(alice);
    let alice = Server::start_as("alice", open(&alice_db), dir.path().into()).await;
    let bob_db = storage(&dir, "bob.sqlite");
    let bob = Server::start_as("bob", open(&bob_db), dir.path().into()).await;
    assert_eq!(get_name(&alice).await, json!({ "name": "Лада" }));
    assert_eq!(get_name(&bob).await, json!({ "name": "Сайя" }));
}

#[tokio::test]
async fn action_id_replays_the_receipt_without_reapplying_the_write() {
    let dir = scratch();
    let db = storage(&dir, "actions.sqlite");
    let route = "/api/assistant-name";
    let action = uuid::Uuid::new_v4().to_string();
    let send = |server: &Server, name: &str| {
        server
            .http
            .post(format!("{}{route}", server.url))
            .header("x-cynosure-action-id", &action)
            .json(&json!({ "name": name }))
            .send()
    };
    let server = Server::start(open(&db), dir.path().into()).await;
    let (first, duplicate) = tokio::join!(send(&server, "Лада"), send(&server, "Лада"));
    for response in [first.unwrap(), duplicate.unwrap()] {
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap(),
            json!({ "name": "Лада" })
        );
    }
    assert_eq!(
        send(&server, "Другое содержимое").await.unwrap().status(),
        StatusCode::CONFLICT
    );
    assert!(
        server
            .post(route, &json!({ "name": "Мира" }))
            .await
            .status()
            .is_success()
    );
    drop(server);

    let server = Server::start(open(&db), dir.path().into()).await;
    let replay = send(&server, "Лада").await.unwrap();
    assert_eq!(
        replay.json::<serde_json::Value>().await.unwrap(),
        json!({ "name": "Лада" })
    );
    assert_eq!(
        server
            .get(route)
            .await
            .json::<serde_json::Value>()
            .await
            .unwrap(),
        json!({ "name": "Мира" })
    );

    let invalid_id = uuid::Uuid::new_v4().to_string();
    for _ in 0..2 {
        let rejected = server
            .http
            .post(format!("{}{route}", server.url))
            .header("x-cynosure-action-id", &invalid_id)
            .json(&json!({ "name": "" }))
            .send()
            .await
            .unwrap();
        assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
        assert_eq!(rejected.headers()["x-cynosure-action-reported"], "1");
    }
    let history = server
        .get("/api/chat")
        .await
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(history["messages"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn chat_send_retry_is_durable_and_outbox_writes_cannot_change_accounts() {
    let dir = scratch();
    let alice_db = storage(&dir, "alice.sqlite");
    let scope_header = "x-cynosure-outbox-scope";
    let key = uuid::Uuid::new_v4().to_string();
    let send = |server: &Server, scope: &str| {
        server
            .http
            .post(format!("{}/api/chat", server.url))
            .header(scope_header, scope)
            .header("x-cynosure-send-id", &key)
            .json(&json!({"text": "/работа", "reply_to": null}))
            .send()
    };
    let alice = Server::start_as("alice", open(&alice_db), dir.path().into()).await;
    let scope = alice.get("/api/chat").await.headers()[scope_header]
        .to_str()
        .unwrap()
        .to_owned();
    let first = send(&alice, &scope).await.unwrap();
    assert_eq!(first.status(), StatusCode::CREATED);
    let first: serde_json::Value = first.json().await.unwrap();
    drop(alice);
    let alice = Server::start_as("alice", open(&alice_db), dir.path().into()).await;
    let replay = send(&alice, &scope).await.unwrap();
    assert_eq!(replay.status(), StatusCode::CREATED);
    let replay: serde_json::Value = replay.json().await.unwrap();
    assert_eq!(first["id"], replay["id"]);
    let log: serde_json::Value = alice.get("/api/chat").await.json().await.unwrap();
    // One user message plus the one assistant-work report, not a second turn.
    assert_eq!(log["messages"].as_array().unwrap().len(), 2);

    let bob = Server::start_as("bob", open(&storage(&dir, "bob.sqlite")), dir.path().into()).await;
    assert_eq!(
        send(&bob, &scope).await.unwrap().status(),
        StatusCode::PRECONDITION_FAILED
    );
    let refused = bob
        .http
        .post(format!("{}/api/chat/decisions", bob.url))
        .header(scope_header, &scope)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::PRECONDITION_FAILED);
    let log: serde_json::Value = bob.get("/api/chat").await.json().await.unwrap();
    assert!(log["messages"].as_array().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_approval_survives_restart_then_http_resumes_run() {
    let dir = scratch();
    let clock = Arc::new(ManualClock::default());
    let storage = UserStorage::new(dir.path().join("alice.sqlite"), clock.clone()).unwrap();
    let assets = dir.path().join("assets");
    std::fs::create_dir(&assets).unwrap();
    std::fs::write(assets.join("index.html"), "<p>synthetic frontend</p>").unwrap();
    let host = open(&storage);
    let server = Server::start(host.clone(), assets.clone()).await;
    assert_eq!(
        server.get("/").await.text().await.unwrap(),
        "<p>synthetic frontend</p>"
    );
    let mut stream = server.events(None).await;
    stream
        .until::<api::Inbox>("inbox", |i| i.approvals.is_empty())
        .await;
    let run = RunId("synthetic-run".into());
    host.start(
        run.clone(),
        Flow {
            title: None,
            trigger: Trigger::Manual,
            entry: "notice".into(),
            nodes: [(
                "notice".into(),
                Node::Plugin {
                    node: NodeKey {
                        plugin: "web".into(),
                        name: "notify".into(),
                    },
                    add_approval: true,
                    overrides: vec![],
                },
            )]
            .into(),
            control_edges: Default::default(),
            data_edges: vec![],
            titles: Default::default(),
        },
        Start::Manual(
            [(
                "message".into(),
                Value::Text("Synthetic review complete".into()),
            )]
            .into(),
        ),
    )
    .await
    .unwrap();
    let pending = stream
        .until::<api::Inbox>("inbox", |i| i.approvals.len() == 1)
        .await;
    drop(stream);
    drop(server);
    drop(host);

    let host = open(&storage);
    let server = Server::start(host.clone(), assets).await;
    let mut stream = server.events(None).await;
    assert_eq!(stream.until::<api::Inbox>("inbox", |_| true).await, pending);
    let mut chat = server.stream("/api/chat/events", None).await;
    let change = chat
        .until::<cynosure_contract::chat::ChatChange>("chat", |change| {
            !change.message.body.pages().is_empty()
        })
        .await;
    let page = &change.message.body.pages()[0];
    let target = json!({
        "message": change.message.id,
        "page": page.id,
        "revision": page.revision,
    });
    let report = || {
        json!({
            "actions": [{
                "id": uuid::Uuid::new_v4(),
                "target": target,
                "reason": "reach",
            }]
        })
    };
    let notice = server
        .post("/api/chat/action-delays", &report())
        .await
        .json::<Option<cynosure_contract::chat::ChatMessage>>()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(notice.reply_to.unwrap().page, Some(page.id));
    let cynosure_contract::chat::ChatBody::Service { text } = notice.body else {
        panic!("expected a service notice");
    };
    let [cynosure_contract::chat::TextPart::Text { text }] = text.as_slice() else {
        panic!("expected one plain notice");
    };
    assert!(text.starts_with("Ещё не выполнил решение: «"));
    assert!(text.ends_with("Не удалось связаться с сервисом. Сделаю, как только он ответит."));
    assert!(
        server
            .post("/api/chat/action-delays", &report())
            .await
            .json::<Option<cynosure_contract::chat::ChatMessage>>()
            .await
            .unwrap()
            .is_none()
    );
    drop(chat);
    let request = &pending.approvals[0];
    let mut decision = json!({"kind":"approval", "run": request.run, "invocation":request.invocation, "verdict":"approved"});
    decision["inputs"] = json!({"message":"not the frozen action"});
    assert_eq!(
        server.post("/api/decisions", &decision).await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    decision.as_object_mut().unwrap().remove("inputs");
    decision["invocation"] = json!("stale");
    assert_eq!(
        server.post("/api/decisions", &decision).await.status(),
        StatusCode::CONFLICT
    );
    assert!(matches!(
        host.status(&run).await.unwrap(),
        Status::AwaitingApproval(_)
    ));
    decision["invocation"] = json!(request.invocation);
    let origin = server
        .http
        .post(format!("{}/api/decisions", server.url))
        .header("Origin", "http://wrong.invalid")
        .json(&decision)
        .send()
        .await
        .unwrap();
    assert_eq!(origin.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        server.post("/api/decisions", &decision).await.status(),
        StatusCode::NO_CONTENT
    );
    assert!(matches!(
        host.status(&run).await.unwrap(),
        Status::ApprovalGrace { .. }
    ));
    let stale = server
        .http
        .post(format!("{}/api/chat/decisions", server.url))
        .header("x-cynosure-action-id", uuid::Uuid::new_v4().to_string())
        .json(&json!({ "target": target, "answer": "yes" }))
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(stale.headers()["x-cynosure-action-reported"], "1");
    let current_notice = server
        .get(&format!("/api/chat/messages/{}", notice.id.0))
        .await
        .json::<cynosure_contract::chat::ChatMessage>()
        .await
        .unwrap();
    let updated_notice = serde_json::to_string(&current_notice.body).unwrap();
    assert!(updated_notice.contains("карточка уже изменилась"));
    assert!(!updated_notice.contains("Пока не удалось связаться"));
    clock.set(300_000);
    let note = stream
        .until::<api::Notification>("notification", |_| true)
        .await;
    assert_eq!(note.invocation, request.invocation);
    assert_eq!(note.message, "Synthetic review complete");
    timeout(Duration::from_secs(5), async {
        while !matches!(host.status(&run).await.unwrap(), Status::Completed { .. }) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        server.post("/api/decisions", &decision).await.status(),
        StatusCode::CONFLICT
    );
    let mut replay = server.events(None).await;
    assert_eq!(
        replay
            .until::<api::Notification>("notification", |_| true)
            .await
            .sequence,
        note.sequence
    );
    let mut reconnect = server.events(Some(&note.sequence)).await;
    assert!(
        reconnect
            .until::<api::Inbox>("inbox", |_| true)
            .await
            .approvals
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn structure_decisions_and_memory_use_only_the_selected_database() {
    let dir = scratch();
    let alice = storage(&dir, "alice.sqlite");
    let bob = storage(&dir, "bob.sqlite");
    let store = alice.open_memory().unwrap();
    let entity = store.reserve_entity("http-test", "entity").unwrap();
    let tag = store.reserve_entity("http-test", "tag").unwrap();
    let source = "source/synthetic#1";
    store.put_source(source, "Unique evidence phrase").unwrap();
    let host = open(&alice);
    let server = Server::start(host, dir.path().join("unused")).await;
    let mut stream = server.events(None).await;
    stream
        .until::<api::Inbox>("inbox", |i| i.questions.is_empty())
        .await;
    // Seed an ordinary entity and propose a tag via the trusted offline APIs.
    store
        .apply_trusted_slot(
            source,
            SlotChange::Set {
                entity: entity.clone(),
                name: "corporate".try_into().unwrap(),
                slot: Slot {
                    type_id: "Contact".into(),
                    value: Value::Record(
                        [(
                            "email".into(),
                            Value::Text("synthetic@example.invalid".into()),
                        )]
                        .into(),
                    ),
                },
            },
        )
        .unwrap();
    let slot_event = store
        .apply_trusted_slot(
            source,
            SlotChange::Set {
                entity: entity.clone(),
                name: "summary".try_into().unwrap(),
                slot: Slot {
                    type_id: "Text".into(),
                    value: Value::Text("Scalar phrase".into()),
                },
            },
        )
        .unwrap();
    let cynosure_contract::slot::SlotWriteReceipt::Written { event } = slot_event else {
        panic!("expected a Set receipt")
    };
    let proposals = store.proposal_writer().unwrap();
    proposals.propose_tag(source, &tag, "Review").unwrap();
    proposals.associate(source, &entity, &tag).unwrap();
    let inbox = stream
        .until::<api::Inbox>("inbox", |i| i.questions.len() == 1)
        .await;
    let question = &inbox.questions[0];
    let choice = question
        .choices
        .iter()
        .find(|c| c.action == api::ChoiceAction::ApproveTag)
        .unwrap();
    let mut decision =
        json!({"kind":"structure", "event":question.event, "key":"stale", "target":null});
    assert_eq!(
        server.post("/api/decisions", &decision).await.status(),
        StatusCode::CONFLICT
    );
    decision["key"] = json!(choice.key);
    let other = Server::start(open(&bob), dir.path().join("unused")).await;
    assert_eq!(
        other.post("/api/decisions", &decision).await.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        other
            .get("/api/memory/source?id=source%2Fsynthetic%231")
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        server.post("/api/decisions", &decision).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        server.post("/api/decisions", &decision).await.status(),
        StatusCode::CONFLICT
    );
    stream
        .until::<api::Inbox>("inbox", |i| i.questions.is_empty())
        .await;
    let tags: api::TagPage = server
        .get("/api/memory/tags")
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tags.tags[0].label, "Review");
    let page: api::EntityPage = server
        .get(&format!("/api/memory/entities?q=Scalar&tag={}", tag.0))
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(page.ids, std::slice::from_ref(&entity.0));
    let detail: api::EntityDetail = server
        .get(&format!("/api/memory/entity?id={}&limit=1", entity.0))
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(detail.slots["corporate"].source, source);
    assert_eq!(detail.id, entity.0);
    assert!(uuid::Uuid::parse_str(&detail.id).is_ok());
    assert_eq!(
        detail.slots["summary"].value,
        json!({"kind":"text", "data":"Scalar phrase"})
    );
    assert_eq!(detail.slots["summary"].event, event.to_string());
    assert_eq!(detail.slots["summary"].type_id, "Text");
    assert_eq!(detail.slots["summary"].source, source);
    assert_eq!(detail.history[0].at, "2026-12-08T09:00:00Z");
    assert!(detail.next_history_after.is_some());
    let text: api::Source = server
        .get("/api/memory/source?id=source%2Fsynthetic%231")
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(text.text, "Unique evidence phrase");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ask_replies_survive_restart_and_resolve_only_the_exact_widget() {
    use cynosure_app::web_ask;
    let dir = scratch();
    let storage = storage(&dir, "ask.sqlite");
    let assets = dir.path().join("assets");
    let host = open(&storage);
    let server = Server::start(host.clone(), assets.clone()).await;
    let ids = [RunId("first".into()), RunId("second".into())];
    for id in &ids {
        host.start(
            id.clone(),
            Flow {
                title: None,
                entry: "ask".into(),
                trigger: Trigger::Manual,
                nodes: [(
                    "ask".into(),
                    Node::Plugin {
                        node: web_ask::registration().key,
                        add_approval: false,
                        overrides: vec![],
                    },
                )]
                .into(),
                control_edges: Default::default(),
                data_edges: vec![],
                titles: Default::default(),
            },
            Start::Manual(
                [(
                    "draft".into(),
                    web_ask::draft_value(api::MessageDraft {
                        recipient: "Synthetic recipient".into(),
                        text: id.0.clone(),
                    }),
                )]
                .into(),
            ),
        )
        .await
        .unwrap();
    }
    let cards = server
        .events(None)
        .await
        .until::<api::Inbox>("inbox", |i| i.asks.len() == 2)
        .await;
    assert!(cards.approvals.is_empty());
    let card = |id: &RunId| {
        cards
            .asks
            .iter()
            .find(|card| card.draft.text == id.0)
            .unwrap()
    };
    drop(server);
    drop(host);
    let host = open(&storage);
    let server = Server::start(host.clone(), assets).await;
    let mut events = server.events(None).await;
    assert_eq!(events.until::<api::Inbox>("inbox", |_| true).await, cards);
    let request =
        |id: &RunId, decision| json!({"kind":"ask","token":card(id).token,"decision":decision});
    let answer = request(&ids[1], json!({"action":"comment","text":"Please revise"}));
    let (a, b) = tokio::join!(
        server.post("/api/decisions", &answer),
        server.post("/api/decisions", &answer)
    );
    let statuses = [a.status(), b.status()];
    assert!(statuses.contains(&StatusCode::NO_CONTENT));
    assert!(statuses.contains(&StatusCode::CONFLICT));
    let snapshot = events
        .until::<api::Inbox>("inbox", |i| i.asks.len() == 1)
        .await;
    assert_eq!(&snapshot.asks[0], card(&ids[0]));
    assert!(matches!(
        host.status(&ids[0]).await.unwrap(),
        Status::AwaitingReply { .. }
    ));
    let answer = request(&ids[0], json!({"action":"reject"}));
    assert_eq!(
        server.post("/api/decisions", &answer).await.status(),
        StatusCode::NO_CONTENT
    );
    for (id, variant, payload) in [
        (&ids[0], "reject", None),
        (
            &ids[1],
            "comment",
            Some(Box::new(Value::Text("Please revise".into()))),
        ),
    ] {
        let outputs = timeout(Duration::from_secs(5), async {
            loop {
                if let Status::Completed { outputs } = host.status(id).await.unwrap() {
                    break outputs;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            outputs["decision"],
            Value::Sum {
                variant: variant.into(),
                payload
            }
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_replays_typed_flow_publication_and_receipts_across_restart() {
    use cynosure_app::chat::show_registration;
    use cynosure_contract::{
        chat::*,
        flow::{ControlEdge, ControlRoute, DataEdge, PortRef},
        plugin::{NodeRegistration, PluginRegistration},
    };
    let dir = scratch();
    let storage = storage(&dir, "alice.sqlite");
    let register = |channels: &mut cynosure_plugin_channels::Channels| -> cynosure_app::Result<_> {
        Ok(channels.register(
            PluginRegistration {
                plugin: "fixture".into(),
                events: Default::default(),
                nodes: vec![NodeRegistration {
                    key: NodeKey {
                        plugin: "fixture".into(),
                        name: "assemble".into(),
                    },
                    inputs: Default::default(),
                    outputs: show_registration().inputs,
                    slot_requirements: vec![],
                    approval: cynosure_contract::approval::CapabilityApproval::NotRequired,
                }],
            },
            "fixture/assemble",
        )?)
    };
    let make_host = || {
        let mut fixture = None;
        let host = UserHost::open(&storage, Arc::new(NoModel), |channels| {
            fixture = Some(register(channels)?);
            Ok(())
        })
        .unwrap();
        (host, fixture.unwrap())
    };
    let (host, fixture) = make_host();
    let assets = dir.path().join("unused");
    let server = Server::start(host.clone(), assets.clone()).await;
    let mut stream = server.stream("/api/chat/events?after=0", None).await;
    let text = vec![
        TextPart::Text {
            text: "<literal> ".into(),
        },
        TextPart::Entity {
            id: ChatEntityId(uuid::Uuid::new_v4()),
            label: "Synthetic person".into(),
        },
    ];
    let run = RunId("chat-from-data-edge".into());
    host.start(
        run.clone(),
        Flow {
            title: None,
            trigger: Trigger::Manual,
            entry: "assemble".into(),
            nodes: [
                (
                    "assemble".into(),
                    Node::Plugin {
                        node: NodeKey {
                            plugin: "fixture".into(),
                            name: "assemble".into(),
                        },
                        add_approval: false,
                        overrides: vec![],
                    },
                ),
                (
                    "show".into(),
                    Node::Plugin {
                        node: show_registration().key,
                        add_approval: false,
                        overrides: vec![],
                    },
                ),
            ]
            .into(),
            control_edges: [(
                "show-next".into(),
                ControlEdge {
                    from: "assemble".into(),
                    to: "show".into(),
                    route: ControlRoute::Next,
                },
            )]
            .into(),
            data_edges: ["text", "service", "notification"]
                .into_iter()
                .map(|port| DataEdge {
                    from: PortRef {
                        node: "assemble".into(),
                        port: port.into(),
                    },
                    to: PortRef {
                        node: "show".into(),
                        port: port.into(),
                    },
                    on: None,
                })
                .collect(),
            titles: Default::default(),
        },
        Start::Manual(Default::default()),
    )
    .await
    .unwrap();
    let command = timeout(Duration::from_secs(3), async {
        loop {
            if let Some(cmd) = fixture.read_after(0, 1).await.unwrap().pop() {
                break cmd;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    fixture
        .reply(
            &command,
            cynosure_contract::channel::NodeOutcome::Succeeded {
                outputs: cynosure_app::chat::show_inputs(
                    text.clone(),
                    false,
                    Some("New update".into()),
                ),
            },
        )
        .await
        .unwrap();
    let added: ChatChange = stream.until("chat", |_| true).await;
    assert!(added.created);
    assert_eq!(added.message.body, ChatBody::Assistant { text });
    assert_eq!(added.notification.unwrap().target.message, added.message.id);
    let message = added.message.id;
    let read_path = format!("/api/chat/messages/{}/read", message.0);
    let read: ChatMessage = server
        .post(&read_path, &json!(null))
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(read.read_by_user);
    let reply: ChatMessage = server
        .post(
            "/api/chat",
            &json!({"text":"ok","reply_to":{"message":message,"page":null}}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(host.chat.unread_user_messages(10).unwrap()[0].id, reply.id);
    host.chat
        .consume_user_message(reply.id, Some("👍".into()))
        .unwrap();
    let first: ChatHistory = server.get("/api/chat?limit=1").await.json().await.unwrap();
    assert_eq!(first.messages[0].id, reply.id);
    let second: ChatHistory = server
        .get(&format!("/api/chat?before={}", first.next_before.unwrap()))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(second.messages[0].id, message);
    drop(stream);
    drop(server);
    drop(host);
    let (host, _) = make_host();
    let server = Server::start(host.clone(), assets).await;
    let mut replay = server
        .stream("/api/chat/events?after=0", Some(&added.sequence))
        .await;
    let updated: ChatChange = replay.until("chat", |_| true).await;
    assert!(!updated.created);
    assert_eq!(updated.message, read);
    assert!(updated.notification.is_none());
    let sent: ChatChange = replay.until("chat", |_| true).await;
    assert!(sent.created);
    assert_eq!(sent.message.id, reply.id);
    let acknowledged: ChatChange = replay.until("chat", |_| true).await;
    assert_eq!(acknowledged.message.id, reply.id);
    assert!(
        matches!(acknowledged.message.body,ChatBody::User {read_by_assistant:true,reaction:Some(r),..} if r=="👍")
    );
    assert!(host.chat.unread_user_messages(10).unwrap().is_empty());
    let history: ChatHistory = server.get("/api/chat").await.json().await.unwrap();
    assert_eq!(history.messages.len(), 2);
    assert_eq!(history.cursor, acknowledged.sequence);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_draft_yes_does_not_release_separate_exact_approval() {
    use cynosure_app::web_ask;
    use cynosure_contract::{
        chat::*,
        flow::{ControlEdge, ControlRoute, DataEdge, PortRef},
        plugin::{NodeRegistration, PluginRegistration},
        types::Type,
    };
    let dir = scratch();
    let clock = Arc::new(ManualClock::default());
    let storage = UserStorage::new(dir.path().join("chat.sqlite"), clock.clone()).unwrap();
    let mut producer = None;
    let assembler = NodeKey {
        plugin: "fixture".into(),
        name: "prepare".into(),
    };
    let host = UserHost::open(&storage, Arc::new(NoModel), |channels| {
        let endpoint = channels.register(
            PluginRegistration {
                plugin: "fixture".into(),
                events: Default::default(),
                nodes: vec![NodeRegistration {
                    key: assembler.clone(),
                    inputs: Default::default(),
                    outputs: [
                        ("draft".into(), web_ask::draft_type()),
                        ("message".into(), Type::Text),
                    ]
                    .into(),
                    slot_requirements: vec![],
                    approval: cynosure_contract::approval::CapabilityApproval::NotRequired,
                }],
            },
            "fixture/prepare",
        )?;
        producer = Some(endpoint);
        Ok(())
    })
    .unwrap();
    let producer = producer.unwrap();
    let server = Server::start(host.clone(), dir.path().join("unused")).await;
    let mut stream = server.stream("/api/chat/events", None).await;
    let run = RunId("draft-and-exact-gate".into());
    host.start(
        run.clone(),
        Flow {
            title: None,
            trigger: Trigger::Manual,
            entry: "prepare".into(),
            nodes: [
                (
                    "prepare".into(),
                    Node::Plugin {
                        node: assembler,
                        add_approval: false,
                        overrides: vec![],
                    },
                ),
                (
                    "review".into(),
                    Node::Plugin {
                        node: web_ask::registration().key,
                        add_approval: false,
                        overrides: vec![],
                    },
                ),
                (
                    "protect".into(),
                    Node::Plugin {
                        node: NodeKey {
                            plugin: "web".into(),
                            name: "notify".into(),
                        },
                        add_approval: true,
                        overrides: vec![],
                    },
                ),
            ]
            .into(),
            control_edges: [
                (
                    "to-review".into(),
                    ControlEdge {
                        from: "prepare".into(),
                        to: "review".into(),
                        route: ControlRoute::Next,
                    },
                ),
                (
                    "to-gate".into(),
                    ControlEdge {
                        from: "review".into(),
                        to: "protect".into(),
                        route: ControlRoute::Next,
                    },
                ),
            ]
            .into(),
            data_edges: [("draft", "review"), ("message", "protect")]
                .into_iter()
                .map(|(port, node)| DataEdge {
                    from: PortRef {
                        node: "prepare".into(),
                        port: port.into(),
                    },
                    to: PortRef {
                        node: node.into(),
                        port: port.into(),
                    },
                    on: None,
                })
                .collect(),
            titles: Default::default(),
        },
        Start::Manual(Default::default()),
    )
    .await
    .unwrap();
    let command = timeout(Duration::from_secs(3), async {
        loop {
            if let Some(cmd) = producer.read_after(0, 1).await.unwrap().pop() {
                break cmd;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    producer
        .reply(
            &command,
            cynosure_contract::channel::NodeOutcome::Succeeded {
                outputs: [
                    (
                        "draft".into(),
                        web_ask::draft_value(api::MessageDraft {
                            recipient: "Synthetic recipient".into(),
                            text: "Review this".into(),
                        }),
                    ),
                    (
                        "message".into(),
                        Value::Text("Frozen external effect".into()),
                    ),
                ]
                .into(),
            },
        )
        .await
        .unwrap();
    let ask: ChatChange = stream
        .until("chat", |c: &ChatChange| {
            c.message
                .body
                .pages()
                .first()
                .is_some_and(|p| p.kind == DecisionKind::DraftReview)
        })
        .await;
    let p = &ask.message.body.pages()[0];
    let link = ChatLink {
        message: ask.message.id,
        page: Some(p.id),
    };
    let user: ChatMessage = server
        .post("/api/chat", &json!({"text":"yes","reply_to":link}))
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(user.reply_to, Some(link));
    let legacy: api::Inbox = server.get("/api/inbox").await.json().await.unwrap();
    let request = json!({"target":{"message":ask.message.id,"page":p.id,"revision":p.revision},"answer":"yes"});
    assert_eq!(
        server.post("/api/chat/decisions", &request).await.status(),
        StatusCode::NO_CONTENT
    );
    let legacy_ask =
        json!({"kind":"ask","token":legacy.asks[0].token,"decision":{"action":"reject"}});
    assert_eq!(
        server.post("/api/decisions", &legacy_ask).await.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        server.post("/api/chat/decisions", &request).await.status(),
        StatusCode::CONFLICT
    );
    let approved: ChatChange = stream
        .until("chat", |c: &ChatChange| {
            c.message.id == ask.message.id
                && c.message.body.pages()[0].state == DecisionState::Approved
        })
        .await;
    assert_eq!(approved.message.body.pages()[0].id, p.id);
    let gate: ChatChange = stream
        .until("chat", |c: &ChatChange| {
            c.message
                .body
                .pages()
                .first()
                .is_some_and(|p| p.kind == DecisionKind::ExactApproval)
        })
        .await;
    assert!(matches!(
        host.status(&run).await.unwrap(),
        Status::AwaitingApproval(_)
    ));
    assert!(
        !host
            .chat
            .changes(0, 100)
            .unwrap()
            .iter()
            .any(|change| change.notification.is_some())
    );
    let approval = gate.message.body.pages().first().unwrap();
    assert_eq!(
        approval.card.draft.as_ref().unwrap().text,
        "Frozen external effect"
    );
    let mut gate_request = json!({"target":{"message":gate.message.id,"page":approval.id,"revision":approval.revision},"answer":"yes"});
    gate_request["inputs"] = json!({"message":"tampered"});
    assert_eq!(
        server
            .post("/api/chat/decisions", &gate_request)
            .await
            .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    gate_request.as_object_mut().unwrap().remove("inputs");
    assert_eq!(
        server
            .post("/api/chat/decisions", &gate_request)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    let held: ChatChange = stream
        .until("chat", |c: &ChatChange| {
            c.message.id == gate.message.id && c.message.body.pages()[0].change_until.is_some()
        })
        .await;
    assert_eq!(held.message.body.pages()[0].change_until, Some(300_000));
    assert!(!held.message.body.pages()[0].undoable);
    let target =
        |revision| json!({"message":gate.message.id,"page":approval.id,"revision":revision});
    let rev = held.message.body.pages()[0].revision;
    assert_eq!(
        server
            .post(
                "/api/chat/decisions/revise",
                &json!({"action":"edit","target":target(rev),"text":"Edited exact action"})
            )
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    let edited: ChatChange = stream
        .until("chat", |c: &ChatChange| {
            c.message.id == gate.message.id && c.message.body.pages()[0].revision > rev
        })
        .await;
    let edited = &edited.message.body.pages()[0];
    assert_eq!(edited.id, approval.id);
    assert_eq!(edited.state, DecisionState::Pending);
    assert_eq!(
        edited.card.draft.as_ref().unwrap().text,
        "Edited exact action"
    );
    clock.set(300_000);
    assert!(matches!(
        host.status(&run).await.unwrap(),
        Status::AwaitingApproval(_)
    ));
    assert!(
        !host
            .chat
            .changes(0, 100)
            .unwrap()
            .iter()
            .any(|change| change.notification.is_some())
    );
    assert_eq!(
        server
            .post(
                "/api/chat/decisions",
                &json!({"target":target(edited.revision),"answer":"yes"})
            )
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    clock.set(600_000);
    let note: ChatChange = stream
        .until("chat", |c: &ChatChange| c.notification.is_some())
        .await;
    assert_eq!(note.notification.unwrap().text, "Edited exact action");
    let gate_link = json!({"message":gate.message.id,"page":approval.id});
    let offer = server.post("/api/chat/automation/offer", &gate_link).await;
    assert_eq!(
        offer
            .error_for_status()
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap(),
        serde_json::Value::Null
    );
    assert_eq!(
        server
            .post(
                "/api/chat/automation",
                &json!({"kind":"offer", "target":gate_link, "mode":"auto"})
            )
            .await
            .status(),
        StatusCode::NOT_FOUND
    );

    let current = host
        .chat
        .get(ChatLink {
            message: gate.message.id,
            page: Some(approval.id),
        })
        .unwrap()
        .unwrap();
    let undo = json!({"message":gate.message.id,"page":approval.id,"revision":current.body.pages()[0].revision});
    assert_eq!(
        server
            .post("/api/chat/decisions/undo", &undo)
            .await
            .status(),
        StatusCode::CONFLICT
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_undo_runs_the_curator_for_the_exact_synonym_merge() {
    use cynosure_contract::chat::*;
    let dir = scratch();
    let storage = storage(&dir, "undo.sqlite");
    let memory = storage.open_memory().unwrap();
    memory
        .put_source("fixture", "Synthetic tag suggestions")
        .unwrap();
    let known = memory.reserve_entity("fixture", "known").unwrap();
    let alias = memory.reserve_entity("fixture", "alias").unwrap();
    let proposer = memory.proposal_writer().unwrap();
    proposer
        .propose_tag("fixture", &known, "Primary label")
        .unwrap();
    let approve = memory
        .reader()
        .open_questions(0, 1)
        .unwrap()
        .remove(0)
        .choices
        .into_iter()
        .find(|c| c.kind() == cynosure_memory_store::ChoiceKind::ApproveTag)
        .unwrap();
    memory
        .curator()
        .unwrap()
        .decide("fixture", &approve)
        .unwrap();
    let event = proposer
        .propose_tag("fixture", &alias, "Followup label")
        .unwrap();
    let host = open(&storage);
    let server = Server::start(host.clone(), dir.path().join("unused")).await;
    let mut stream = server.stream("/api/chat/events", None).await;
    let created: ChatChange = stream.until("chat", |c: &ChatChange| c.created).await;
    let tag = &created.message.body.pages()[0];
    let inbox: api::Inbox = server.get("/api/inbox").await.json().await.unwrap();
    let approve_key = &inbox.questions[0]
        .choices
        .iter()
        .find(|c| matches!(c.action, api::ChoiceAction::ApproveTag))
        .unwrap()
        .key;
    let preview: api::Choice = server
        .post(
            "/api/decisions/synonym-preview",
            &json!({"event":event.to_string(),"key":approve_key,"target":known.0}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(server.post("/api/decisions",&json!({"kind":"structure","event":event.to_string(),"key":preview.key,"target":known.0})).await.status(),StatusCode::NO_CONTENT);
    let merged: ChatChange = stream
        .until("chat", |c: &ChatChange| {
            c.message.id == created.message.id && c.message.body.pages()[0].undoable
        })
        .await;
    let undo = json!({"message":created.message.id,"page":tag.id,"revision":merged.message.body.pages()[0].revision});
    assert_eq!(
        memory.reader().slot_entity(&alias).unwrap().unwrap().id,
        known
    );
    assert_eq!(
        server
            .post("/api/chat/decisions/undo", &undo)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        memory.reader().slot_entity(&alias).unwrap().unwrap().id,
        alias
    );
    assert_eq!(
        server
            .post("/api/chat/decisions/undo", &undo)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(host.chat.history(None, 50).unwrap().pending_count, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn entity_profile_projects_only_evidenced_fields_and_links_for_selected_user() {
    let dir = scratch();
    let alice = storage(&dir, "alice.sqlite");
    let bob = storage(&dir, "bob.sqlite");
    let store = alice.open_memory().unwrap();
    let reserve = |key| store.reserve_entity("profile-test", key).unwrap();
    let person = reserve("person");
    let task = reserve("task");
    let request = reserve("request");
    let mail = reserve("mail");
    let meeting = reserve("meeting");
    let unlinked = reserve("unlinked");
    let seed = |id: &cynosure_contract::types::EntityId,
                name: &str,
                type_id: &str,
                value,
                source: &str| {
        store
            .put_source(source, "Synthetic source body (not a display field)")
            .unwrap();
        store
            .apply_trusted_slot(
                source,
                SlotChange::Set {
                    entity: id.clone(),
                    name: name.try_into().unwrap(),
                    slot: Slot {
                        type_id: type_id.into(),
                        value,
                    },
                },
            )
            .unwrap();
    };
    let t = |s: &str| Value::Text(s.into());
    seed(
        &person,
        "person",
        "Person",
        Value::Record(
            [
                ("name".into(), t("Taylor Example")),
                ("position".into(), t("Coordinator")),
                ("role_for_leader".into(), t("")),
                ("reports_to".into(), t("")),
            ]
            .into(),
        ),
        "directory",
    );
    seed(
        &person,
        "corporate",
        "Contact",
        Value::Record([("email".into(), t("not-for-display@example.test"))].into()),
        "directory",
    );
    seed(
        &person,
        "fact",
        "ProfileFact",
        Value::Record([("text".into(), t("Runs onboarding sessions"))].into()),
        "note",
    );
    for id in [&task, &unlinked] {
        seed(
            id,
            "task",
            "Task",
            Value::Record(
                [
                    ("title".into(), t("Stage a laptop")),
                    ("status".into(), t("open")),
                ]
                .into(),
            ),
            "tasks",
        );
    }
    seed(
        &task,
        "assignment",
        "Assignment",
        Value::Record(
            [
                ("owner".into(), Value::EntityRef(person.clone())),
                (
                    "due".into(),
                    Value::Time("2026-12-07T00:00:00+03:00".into()),
                ),
            ]
            .into(),
        ),
        "tasks",
    );
    seed(
        &request,
        "request",
        "ProfileRequest",
        Value::Record(
            [
                ("title".into(), t("Arrange access")),
                ("status".into(), t("")),
                ("waiting".into(), t("Waiting for owner")),
            ]
            .into(),
        ),
        "request",
    );
    seed(
        &mail,
        "mail",
        "ProfileMail",
        Value::Record(
            [
                ("title".into(), t("Welcome message")),
                ("status".into(), t("")),
                ("waiting".into(), t("")),
            ]
            .into(),
        ),
        "mail",
    );
    seed(
        &meeting,
        "meeting",
        "ProfileMeeting",
        Value::Record(
            [
                ("title".into(), t("Weekly catch-up")),
                (
                    "start".into(),
                    Value::Time("2026-12-07T10:00:00+03:00".into()),
                ),
                (
                    "end".into(),
                    Value::Time("2026-12-07T10:30:00+03:00".into()),
                ),
                ("about".into(), t("")),
            ]
            .into(),
        ),
        "calendar",
    );
    seed(
        &meeting,
        "attendee",
        "ProfileAttendee",
        Value::Record([("target".into(), Value::EntityRef(person.clone()))].into()),
        "calendar",
    );
    for (from, slot, target, source) in [
        (&person, "links_task", &task, "note"),
        (&person, "links_request", &request, "note"),
        (&mail, "about", &person, "mail"),
    ] {
        seed(
            from,
            slot,
            "ProfileLink",
            Value::Record([("target".into(), Value::EntityRef(target.clone()))].into()),
            source,
        );
    }
    let server = Server::start(open(&alice), dir.path().join("unused")).await;
    let path = format!("/api/entity-profile?id={}", person.0);
    let res = server.get(&path).await;
    assert_eq!(res.headers()["cache-control"], "no-store");
    let body = res.error_for_status().unwrap().text().await.unwrap();
    assert!(!body.contains("not-for-display") && !body.contains("Synthetic source body"));
    let profile: api::EntityProfile = serde_json::from_str(&body).unwrap();
    assert_eq!(profile.id, person.0);
    assert_eq!(
        profile.name,
        api::ProfileLine {
            text: "Taylor Example".into(),
            source: "directory".into()
        }
    );
    assert_eq!(profile.role.unwrap().text, "Coordinator");
    assert_eq!(
        profile.facts,
        [api::ProfileLine {
            text: "Runs onboarding sessions".into(),
            source: "note".into()
        }]
    );
    assert!(!profile.related_truncated);
    assert_eq!(profile.related.len(), 4);
    let find = |id: &cynosure_contract::types::EntityId| {
        profile.related.iter().find(|r| r.id == id.0).unwrap()
    };
    let linked_task = find(&task);
    assert_eq!(linked_task.kind, api::ProfileRelatedKind::Task);
    assert_eq!(linked_task.relation_sources, ["note", "tasks"]);
    assert_eq!(
        linked_task.due.as_ref().unwrap().text,
        "2026-12-07T00:00:00+03:00"
    );
    assert_eq!(linked_task.status.as_ref().unwrap().text, "open");
    assert_eq!(
        find(&request).waiting.as_ref().unwrap().text,
        "Waiting for owner"
    );
    assert!(find(&request).status.is_none());
    assert_eq!(find(&mail).kind, api::ProfileRelatedKind::Mail);
    assert!(find(&mail).due.is_none() && find(&mail).waiting.is_none());
    let linked_meeting = find(&meeting);
    assert_eq!(linked_meeting.kind, api::ProfileRelatedKind::Meeting);
    assert_eq!(
        linked_meeting.start,
        Some(api::ProfileLine {
            text: "2026-12-07T10:00:00+03:00".into(),
            source: "calendar".into(),
        })
    );
    assert!(linked_task.start.is_none());
    assert_eq!(server.get(&path).await.text().await.unwrap(), body);
    assert_eq!(
        server.get("/api/entity-profile?id=").await.status(),
        StatusCode::BAD_REQUEST
    );
    let task_profile: api::EntityProfile = server
        .get(&format!(
            "/api/entity-profile?id={}&context=tasks&focus=due,status,agenda",
            task.0
        ))
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(task_profile.kind, api::ProfileKind::Task);
    assert_eq!(
        task_profile
            .focus
            .iter()
            .map(|r| r.field)
            .collect::<Vec<_>>(),
        [api::ProfileField::Due, api::ProfileField::Status]
    );
    assert!(task_profile.details.is_empty());
    assert!(task_profile.related.iter().any(|row| row.id == person.0));
    assert!(task_profile.agent_note.is_none());
    assert_eq!(
        server.get(&format!("{path}&focus=due,due")).await.status(),
        StatusCode::BAD_REQUEST
    );
    let other = Server::start(open(&bob), dir.path().join("unused")).await;
    assert_eq!(other.get(&path).await.status(), StatusCode::NOT_FOUND);
}
