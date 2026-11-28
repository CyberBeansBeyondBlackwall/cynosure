use std::{
    sync::atomic::{AtomicI64, Ordering},
    time::Duration,
};

use cynosure_contract::{
    channel::{Direction, StreamKey},
    clock::Clock,
    journal::Journal,
    slot::SlotWriteReceipt,
};

use super::*;
use crate::{DemoClock, NoModel, api::AskDecision};

struct Moved(AtomicI64);
impl Clock for Moved {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}
impl Moved {
    fn set(&self, stamp: &str) {
        self.0.store(
            DemoClock::fixed_rfc3339(stamp).unwrap().now_ms(),
            Ordering::SeqCst,
        );
    }
}

fn fields(values: &[(&str, Value)]) -> Value {
    Value::Record(
        values
            .iter()
            .map(|(k, v)| ((*k).into(), v.clone()))
            .collect(),
    )
}

fn write(memory: &MemoryStore, source: &str, change: SlotChange) -> SlotWriteReceipt {
    memory.apply_trusted_slot(source, change).unwrap()
}
fn create(memory: &MemoryStore, source: &str) -> EntityId {
    let SlotWriteReceipt::Created { entity, .. } = write(memory, source, SlotChange::Create {})
    else {
        panic!()
    };
    entity
}
fn set(
    memory: &MemoryStore,
    source: &str,
    entity: &EntityId,
    name: &str,
    type_id: &str,
    value: Value,
) {
    write(
        memory,
        source,
        SlotChange::Set {
            entity: entity.clone(),
            name: name.try_into().unwrap(),
            slot: Slot {
                type_id: type_id.into(),
                value,
            },
        },
    );
}
fn assignment(owner: &EntityId, due: &str) -> Value {
    fields(&[
        ("owner", Value::EntityRef(owner.clone())),
        ("due", Value::Time(due.into())),
    ])
}
const ORIGIN: &str = "demo:tasks.csv:synthetic";
const MAIL: &str = "demo:inbox.csv:synthetic";
const DUE: &str = "2031-06-03T09:00:00+03:00";
const BODY: &str = "The artwork date depends on approval. The printer closes Friday.";

struct Fixture {
    _dir: tempfile::TempDir,
    clock: Arc<Moved>,
    memory: Arc<MemoryStore>,
    task: EntityId,
    owner: EntityId,
}
impl Fixture {
    fn new() -> Self {
        let tmp = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tmp");
        std::fs::create_dir_all(&tmp).unwrap();
        let dir = tempfile::tempdir_in(tmp).unwrap();
        let clock = Arc::new(Moved(0.into()));
        clock.set("2031-06-02T12:00:00+03:00");
        let storage = UserStorage::new(dir.path().join("test.sqlite"), clock.clone()).unwrap();
        let memory = storage.open_memory().unwrap();
        memory.put_source(ORIGIN, "synthetic task source").unwrap();
        memory.put_source(MAIL, &serde_json::json!({ "received": "2031-06-02 13:00", "subject": "Artwork", "body": BODY }).to_string()).unwrap();
        let owner = create(&memory, ORIGIN);
        set(
            &memory,
            ORIGIN,
            &owner,
            "person",
            "Person",
            fields(&[
                ("name", text("Alice Example")),
                ("position", text("Designer")),
                ("role_for_leader", text("Owner")),
                ("reports_to", text("")),
            ]),
        );
        let task = Self::add_task(&memory, &owner, ORIGIN, DUE);
        Self {
            _dir: dir,
            clock,
            memory,
            task,
            owner,
        }
    }
    fn add_task(memory: &MemoryStore, owner: &EntityId, source: &str, due: &str) -> EntityId {
        let task = create(memory, source);
        set(
            memory,
            source,
            &task,
            "task",
            "Task",
            fields(&[
                ("title", text("Deliver artwork")),
                ("status", text("imported-new")),
            ]),
        );
        set(
            memory,
            source,
            &task,
            "assignment",
            "Assignment",
            assignment(owner, due),
        );
        task
    }
    fn due(&self) -> Value {
        self.memory
            .reader()
            .slot_entity(&self.task)
            .unwrap()
            .unwrap()
            .slots["assignment"]
            .slot
            .value
            .clone()
    }
    fn effects(&self) -> Vec<cynosure_memory_store::SlotEvent> {
        self.memory
            .reader()
            .slot_history(&self.task, 0, 128)
            .unwrap()
            .into_iter()
            .filter(|e| e.source.starts_with("assignment-followup:"))
            .collect()
    }
}

#[test]
fn uses_scheduled_time_and_historical_deadline_not_processing_time_or_imported_status() {
    let f = Fixture::new();
    let reader = f.memory.reader();
    assert!(
        snapshot::scan(&reader, &Scope::default(), DUE)
            .unwrap()
            .is_empty()
    );
    f.clock.set("2031-06-04T12:00:00+03:00");
    set(
        &f.memory,
        ORIGIN,
        &f.task,
        "assignment",
        "Assignment",
        assignment(&f.owner, "2031-06-20T12:00:00+03:00"),
    );
    let rows = snapshot::scan(&reader, &Scope::default(), "2031-06-03T10:00:00+03:00").unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].overdue);
    assert_eq!(rows[0].status, "imported-new");
    assert_eq!(rows[0].due, DUE);
    assert!(
        snapshot::scan(&reader, &Scope::default(), "2031-06-04T12:00:01+03:00")
            .unwrap()
            .is_empty()
    );
}

struct Judge(&'static str, &'static str);
impl Think for Judge {
    fn think(&self, req: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move {
            assert_eq!(req.inputs["mail_body"], text(BODY));
            assert_eq!(req.inputs.len(), 5);
            Ok(fields(&[("kind", text(self.0)), ("quote", text(self.1))]))
        })
    }
}

#[tokio::test]
async fn wrong_condition_is_not_flagged_and_ambiguous_condition_is_only_advisory() {
    let f = Fixture::new();
    let scope = Scope {
        evidence: [(ORIGIN.into(), MAIL.into())].into(),
        ..Default::default()
    };
    let reader = f.memory.reader();
    assert!(
        snapshot::scan(&reader, &scope, "2031-06-02T12:45:00+03:00")
            .unwrap()
            .is_empty(),
        "future mail is not evidence"
    );
    let c = snapshot::scan(&reader, &scope, "2031-06-02T13:00:00+03:00")
        .unwrap()
        .pop()
        .unwrap();
    assert!(!c.overdue);
    let inv = InvocationRef {
        run: cynosure_contract::channel::RunId("test".into()),
        invocation: cynosure_contract::channel::InvocationId("test".into()),
    };
    let host = |kind, quote| Followup {
        automation: crate::chat::ChatStore::open(std::path::Path::new(":memory:")).unwrap(),
        memory: f.memory.clone(),
        scope: scope.clone(),
        judgment: Arc::new(Judge(kind, quote)),
    };
    assert!(
        host("irrelevant", "")
            .review(&c, inv.clone())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        host("ambiguous", "unrelated fabricated quote")
            .review(&c, inv.clone())
            .await
            .is_err()
    );
    assert!(
        host("change_due", "The printer closes Friday.")
            .review(&c, inv.clone())
            .await
            .is_err()
    );
    let card = host("ambiguous", "The artwork date depends on approval.")
        .review(&c, inv)
        .await
        .unwrap()
        .unwrap();
    assert!(card.0.text.contains("не просрочено"));
    assert!(card.0.text.contains("Условие срока не прояснено"));
    assert!(
        card.0
            .text
            .contains("The artwork date depends on approval.")
    );
    assert!(card.0.text.contains(MAIL));
    assert!(f.effects().is_empty());
    assert_eq!(f.due(), assignment(&f.owner, DUE));
}

async fn ask(host: &UserHost) -> crate::api::Ask {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let asks = web_ask::pending(host).await.unwrap();
            if let Some(card) = asks.into_iter().next() {
                return card;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("review card")
}
async fn wait(host: &UserHost, run: &cynosure_contract::channel::RunId) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match host.status(run).await.unwrap() {
                Status::Completed { .. } => return,
                status @ Status::Failed { .. } => panic!("{status:?}"),
                _ => tokio::time::sleep(Duration::from_millis(15)).await,
            }
        }
    })
    .await
    .unwrap();
}
async fn decide(host: &Arc<UserHost>, card: crate::api::Ask, decision: AskDecision) {
    assert!(
        web_ask::decide(host.clone(), card.token.parse().unwrap(), decision)
            .await
            .unwrap()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scheduler_and_web_approval_preserve_audit_history() {
    let f = Fixture::new();
    let host = open(
        UserStorage::new(f._dir.path().join("test.sqlite"), f.clock.clone()).unwrap(),
        "Europe/Moscow",
        Scope::default(),
        Arc::new(NoModel),
    )
    .unwrap();
    host.tick_scheduler().await.unwrap();
    assert!(
        host.executor.runs().await.unwrap().is_empty(),
        "no default cadence"
    );
    let driver = tokio::spawn({
        let host = host.clone();
        async move { host.drive().await }
    });
    let schedule = create_schedule(&host, "0,1,2 10 3 6 *".into())
        .await
        .unwrap();
    wait(&host, &schedule).await;
    f.clock.set("2031-06-03T10:00:01+03:00");
    let first = ask(&host).await;
    assert!(first.draft.text.contains("10:00:00") || first.draft.text.contains("07:00:00"));
    assert!(first.draft.text.contains("imported-new"));
    assert!(first.draft.text.contains(ORIGIN));
    assert!(f.effects().is_empty());
    let old_token = first.token.parse().unwrap();
    decide(&host, first, AskDecision::Approve).await;
    assert!(
        !web_ask::decide(host.clone(), old_token, AskDecision::Approve)
            .await
            .unwrap()
    );
    f.clock.set("2031-06-03T10:01:10+03:00");
    let second = ask(&host).await;
    assert_eq!(f.effects().len(), 1);
    assert_eq!(f.due(), assignment(&f.owner, DUE));
    let new = "2031-06-06T11:00:00+03:00";
    decide(
        &host,
        second,
        AskDecision::Comment {
            text: format!("due {new}"),
        },
    )
    .await;
    let confirmation = ask(&host).await;
    assert!(confirmation.draft.text.contains(new));
    assert_eq!(f.effects().len(), 1);
    assert_eq!(f.due(), assignment(&f.owner, DUE));
    decide(&host, confirmation, AskDecision::Reject).await;
    f.clock.set("2031-06-03T10:02:01+03:00");
    let third = ask(&host).await;
    assert_eq!(f.effects().len(), 1);
    decide(
        &host,
        third,
        AskDecision::Comment {
            text: format!("due {new}"),
        },
    )
    .await;
    let confirmation = ask(&host).await;
    decide(&host, confirmation, AskDecision::Approve).await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while f.effects().len() != 2 {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(f.due(), assignment(&f.owner, new));
    let events = f.effects();
    assert_eq!(events[0].changes[0].name.as_str(), REMINDER);
    assert_eq!(events[1].changes[0].name.as_str(), "assignment");
    for e in events {
        assert!(e.invocation.is_some());
        assert!(
            f.memory
                .reader()
                .source(&e.source)
                .unwrap()
                .unwrap()
                .contains(ORIGIN)
        );
    }
    assert!(
        host.journal
            .read_after(
                StreamKey {
                    plugin: "mail".into(),
                    direction: Direction::Outbound
                },
                0,
                128
            )
            .await
            .unwrap()
            .is_empty()
    );
    driver.abort();
}

#[test]
fn ambiguous_or_inexact_comment_cannot_request_a_change() {
    for comment in [
        "Due next Friday",
        "due 2031-06-06",
        "due 2031-06-06T11:00:00",
        "due 2031-06-03T06:00:00Z",
        "due 2031-06-06T11:00:00+03:00 unless delayed",
    ] {
        let decision = Value::Sum {
            variant: "comment".into(),
            payload: Some(Box::new(text(comment))),
        };
        assert!(Change::from_comment(&decision, DUE).is_none(), "{comment}");
    }
}

const FIRST_COMMENT: &str = "Say it is due Tuesday without asking a question";
const SECOND_COMMENT: &str = "Make the first sentence more formal";
const FIRST_REVISION: &str = "Alice Example, Deliver artwork is due Tuesday.";
const SECOND_REVISION: &str = "Dear Alice Example: Deliver artwork is due Tuesday.";

struct ReminderModel;
impl Think for ReminderModel {
    fn think(&self, req: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move {
            if req.invocation.run.0.starts_with("chat-reply/") {
                assert!(
                    string(&req.inputs["target"])
                        .unwrap()
                        .contains("draft_review")
                );
                return Ok(fields(&[("kind", text("revise")), ("value", text(""))]));
            }
            assert_eq!(req.spec.response, web_ask::draft_type());
            assert_eq!(req.inputs["recipient"], text("Alice Example"));
            assert_eq!(req.inputs["title"], text("Deliver artwork"));
            let (recipient, body) = match string(&req.inputs["comment"]).unwrap() {
                FIRST_COMMENT => {
                    assert!(string(&req.inputs["previous"]).unwrap().contains(DUE));
                    ("Alice Example", FIRST_REVISION)
                }
                SECOND_COMMENT => {
                    assert_eq!(req.inputs["previous"], text(FIRST_REVISION));
                    ("Alice Example", SECOND_REVISION)
                }
                "Change the recipient" => ("Someone Else", FIRST_REVISION),
                "Remove the task" => ("Alice Example", "Due Tuesday."),
                "Return an empty draft" => ("Alice Example", "  "),
                _ => panic!("unexpected model input"),
            };
            Ok(fields(&[
                ("recipient", text(recipient)),
                ("text", text(body)),
            ]))
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_revises_in_place_and_only_the_latest_ask_can_record_the_reminder() {
    use cynosure_contract::chat::{ChatLink, ChatSend, DecisionState};

    let f = Fixture::new();
    let open_host = || {
        open(
            UserStorage::new(f._dir.path().join("test.sqlite"), f.clock.clone()).unwrap(),
            "Europe/Moscow",
            Scope::default(),
            Arc::new(ReminderModel),
        )
        .unwrap()
    };
    let drive = |host: Arc<UserHost>| tokio::spawn(async move { host.drive().await });
    let host = open_host();
    let driver = drive(host.clone());
    let schedule = create_schedule(&host, "0 10 3 6 *".into()).await.unwrap();
    wait(&host, &schedule).await;
    f.clock.set("2031-06-03T10:00:01+03:00");
    let mut pending = ask(&host).await;
    crate::chat::sync(&host).await.unwrap();
    let card = host.chat.history(None, 1).unwrap().messages.remove(0);
    let first = card.body.pages()[0].clone();
    let link = ChatLink {
        message: card.id,
        page: Some(first.id),
    };
    let send = |host: &UserHost, body: &str| {
        host.chat
            .send(
                f.clock.now_ms(),
                ChatSend {
                    scenario_revision: None,
                    text: body.into(),
                    reply_to: Some(link),
                },
            )
            .unwrap()
            .unwrap();
    };
    let mut expected = first.clone();
    for (comment, revised) in [
        (FIRST_COMMENT, FIRST_REVISION),
        (SECOND_COMMENT, SECOND_REVISION),
    ] {
        send(&host, comment);
        // Two replies aimed at the same frozen page: only the first can feed the ask.
        send(&host, "Stale second answer");
        assert!(
            crate::chat::step_replies(&host, &ReminderModel)
                .await
                .unwrap()
        );
        let old = pending.token.parse().unwrap();
        pending = ask(&host).await;
        crate::chat::sync(&host).await.unwrap();
        assert!(
            crate::chat::step_replies(&host, &ReminderModel)
                .await
                .unwrap()
        );
        assert!(
            !crate::chat::step_replies(&host, &ReminderModel)
                .await
                .unwrap()
        );
        let cards: Vec<_> = host
            .chat
            .history(None, 16)
            .unwrap()
            .messages
            .into_iter()
            .filter(|m| !m.body.pages().is_empty())
            .collect();
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].id, link.message);
        let page = &cards[0].body.pages()[0];
        assert_eq!(page.id, first.id);
        assert!(page.revision > expected.revision);
        assert_eq!(page.state, DecisionState::Pending);
        expected
            .previous_drafts
            .push(expected.card.draft.clone().unwrap());
        assert_eq!(page.previous_drafts, expected.previous_drafts);
        assert_eq!(page.card.draft.as_ref().unwrap().text, revised);
        assert_eq!(pending.draft.text, revised);
        assert_eq!(pending.draft.recipient, "Alice Example");
        assert_ne!(pending.token.parse::<u64>().unwrap(), old);
        assert!(
            !web_ask::decide(host.clone(), old, AskDecision::Approve)
                .await
                .unwrap()
        );
        assert!(f.effects().is_empty());
        assert_eq!(f.due(), assignment(&f.owner, DUE));
        expected = page.clone();
    }
    driver.abort();
    let _ = driver.await;
    drop(host);
    let host = open_host();
    crate::chat::sync(&host).await.unwrap();
    assert_eq!(
        host.chat.get(link).unwrap().unwrap().body.pages()[0],
        expected
    );
    assert_eq!(ask(&host).await.token, pending.token);
    let driver = drive(host.clone());
    let token = pending.token.parse().unwrap();
    decide(&host, pending, AskDecision::Approve).await;
    assert!(
        !web_ask::decide(host.clone(), token, AskDecision::Approve)
            .await
            .unwrap()
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        while f.effects().is_empty() {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(f.effects().len(), 1);
    assert_eq!(f.effects()[0].changes[0].name.as_str(), REMINDER);
    let current = f.memory.reader().slot_entity(&f.task).unwrap().unwrap();
    assert_eq!(current.slots[REMINDER].slot.value, text(SECOND_REVISION));
    assert_eq!(f.due(), assignment(&f.owner, DUE));
    assert!(
        host.journal
            .read_after(
                StreamKey {
                    plugin: "mail".into(),
                    direction: Direction::Outbound
                },
                0,
                128
            )
            .await
            .unwrap()
            .is_empty()
    );
    driver.abort();
}

#[tokio::test]
async fn invalid_model_drafts_are_not_replacement_asks() {
    let f = Fixture::new();
    let candidate = snapshot::scan(
        &f.memory.reader(),
        &Scope::default(),
        "2031-06-03T10:00:00+03:00",
    )
    .unwrap()
    .pop()
    .unwrap();
    let inv = InvocationRef {
        run: cynosure_contract::channel::RunId("test".into()),
        invocation: cynosure_contract::channel::InvocationId("test".into()),
    };
    let previous = fields(&[
        ("recipient", text("Alice Example")),
        ("text", text("Deliver artwork.")),
    ]);
    for comment in [
        "Change the recipient",
        "Remove the task",
        "Return an empty draft",
    ] {
        assert!(
            revision::revise(&ReminderModel, inv.clone(), &candidate, &previous, comment)
                .await
                .is_err()
        );
    }
    assert!(f.effects().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automation_is_enrolled_only_after_yes_and_reports_the_actual_local_effect() {
    use cynosure_contract::chat::{ChatBody, ChatLink, DecisionState};
    use serde_json::{Value as Json, json};

    let f = Fixture::new();
    let db = f._dir.path().join("test.sqlite");
    let open_host = || {
        open_with_digest(
            UserStorage::new(&db, f.clock.clone())
                .unwrap()
                .with_morning_model(Arc::new(crate::morning_digest::StubModel)),
            "Europe/Moscow",
            Scope {
                evidence: [(ORIGIN.into(), MAIL.into())].into(),
                ..Default::default()
            },
            Arc::new(Judge(
                "discrepancy",
                "The artwork date depends on approval.",
            )),
            true,
        )
        .unwrap()
    };
    let host = open_host();
    let driver = tokio::spawn({
        let host = host.clone();
        async move { host.drive().await }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/chat", listener.local_addr().unwrap());
    let app = crate::router(
        crate::MockUser::new("test".into(), host.clone()),
        f._dir.path().into(),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let post = |path: &str, body: Json| http.post(format!("{url}{path}")).json(&body).send();
    let card = || async {
        ask(&host).await;
        crate::chat::sync(&host).await.unwrap();
        let msg = host
            .chat
            .history(None, 30)
            .unwrap()
            .messages
            .into_iter()
            .find(|m| {
                m.body
                    .pages()
                    .iter()
                    .any(|p| p.state == DecisionState::Pending)
            })
            .unwrap();
        let p = msg
            .body
            .pages()
            .iter()
            .find(|p| p.state == DecisionState::Pending)
            .unwrap();
        (
            ChatLink {
                message: msg.id,
                page: Some(p.id),
            },
            json!({"message":msg.id,"page":p.id,"revision":p.revision}),
        )
    };
    let automation = "/automation";
    let offer = "/automation/offer";
    let expect_json = |r: reqwest::Response| async {
        r.error_for_status().unwrap().json::<Json>().await.unwrap()
    };

    let schedule = create_schedule(&host, "0,3,6,9 10 3 6 *".into())
        .await
        .unwrap();
    wait(&host, &schedule).await;
    let digest = create_digest_schedule(&host, "2,8 10 3 6 *".into())
        .await
        .unwrap();
    wait(&host, &digest).await;
    f.clock.set("2031-06-03T10:00:01+03:00");
    let (link, target) = card().await;
    assert_eq!(
        expect_json(post(offer, json!(link)).await.unwrap()).await,
        Json::Null
    );
    assert_eq!(
        post(
            automation,
            json!({"kind":"offer","mode":"auto","target":link})
        )
        .await
        .unwrap()
        .status(),
        404
    );
    assert_eq!(
        post("/decisions", json!({"target":target,"answer":"no"}))
            .await
            .unwrap()
            .status(),
        204
    );
    assert_eq!(
        expect_json(post(offer, json!(link)).await.unwrap()).await,
        Json::Null
    );
    assert!(f.effects().is_empty());
    f.clock.set("2031-06-03T10:02:01+03:00");
    tokio::time::timeout(Duration::from_secs(10), async {
        while !host
            .chat
            .history(None, 30)
            .unwrap()
            .messages
            .iter()
            .any(|m| matches!(m.body, ChatBody::Morning { .. }))
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    f.clock.set("2031-06-03T10:03:01+03:00");
    let (link, target) = card().await;
    assert_eq!(
        post("/decisions", json!({"target":target,"answer":"yes"}))
            .await
            .unwrap()
            .status(),
        204
    );
    assert_eq!(
        post("/decisions", json!({"target":target,"answer":"yes"}))
            .await
            .unwrap()
            .status(),
        409
    );
    assert_eq!(
        expect_json(post(offer, json!(link)).await.unwrap()).await,
        "local_deadline_reminder"
    );
    // Dismiss and the explicit Ask choice share this endpoint and mode.
    let ask_update = json!({"kind":"offer","mode":"ask","target":link});
    assert_eq!(
        expect_json(post(automation, ask_update.clone()).await.unwrap()).await["revision"],
        "1"
    );
    assert_eq!(post(automation, ask_update).await.unwrap().status(), 409);
    assert_eq!(
        expect_json(post(offer, json!(link)).await.unwrap()).await,
        Json::Null
    );
    let edit = |revision: &str, mode: &str| json!({"kind":"edit","case":"local_deadline_reminder","revision":revision,"mode":mode});
    assert_eq!(
        expect_json(post(automation, edit("1", "auto")).await.unwrap()).await["revision"],
        "2"
    );
    assert_eq!(
        post(automation, edit("1", "ask")).await.unwrap().status(),
        409
    );
    assert_eq!(
        open_host()
            .chat
            .automation_rule()
            .unwrap()
            .unwrap()
            .revision,
        "2"
    );
    let services = host
        .chat
        .history(None, 30)
        .unwrap()
        .messages
        .into_iter()
        .filter(|m| matches!(m.body, ChatBody::Service { .. }))
        .collect::<Vec<_>>();
    assert_eq!(services.len(), 2);
    for row in services {
        assert_eq!(host.chat.automation_links(row.id).unwrap(), [-1]);
    }

    f.clock.set("2031-06-03T10:06:01+03:00");
    use cynosure_contract::{
        channel::{Direction, StreamKey},
        journal::Journal,
    };
    let effects = StreamKey {
        plugin: "automation-effects".into(),
        direction: Direction::Inbound,
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        while host
            .journal
            .read_after(effects.clone(), 0, 10)
            .await
            .unwrap()
            .is_empty()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(host.chat.history(None, 30).unwrap().pending_count, 0);
    assert!(web_ask::pending(&host).await.unwrap().is_empty());
    assert_eq!(f.effects().len(), 2);
    assert_eq!(f.due(), assignment(&f.owner, DUE));
    assert_eq!(
        expect_json(post(automation, edit("2", "ask")).await.unwrap()).await["revision"],
        "3"
    );
    f.clock.set("2031-06-03T10:08:01+03:00");
    let morning = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(m) = host
                .chat
                .history(None, 30)
                .unwrap()
                .messages
                .into_iter()
                .find(|m| matches!(&m.body, ChatBody::Morning {done, ..} if done.len() == 1))
            {
                break m;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(host.chat.automation_links(morning.id).unwrap(), [0]);
    f.clock.set("2031-06-03T10:09:01+03:00");
    let (latest, _) = card().await;
    assert_ne!(latest, link);
    assert_eq!(
        expect_json(post(offer, json!(latest)).await.unwrap()).await,
        Json::Null
    );
    driver.abort();
    server.abort();
    let _ = driver.await;
    let reopened = open_host();
    flush_automation(&reopened).await.unwrap();
    assert_eq!(
        reopened
            .journal
            .read_after(effects, 0, 10)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        reopened.chat.automation_rule().unwrap().unwrap().revision,
        "3"
    );
}
