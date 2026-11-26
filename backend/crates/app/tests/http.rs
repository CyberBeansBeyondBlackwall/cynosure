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
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let user = MockUser::new("synthetic-user".into(), host.clone());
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
        let mut req = self.http.get(format!("{}/api/events", self.url));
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_approval_survives_restart_then_http_resumes_run() {
    let dir = scratch();
    let storage = storage(&dir, "alice.sqlite");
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
