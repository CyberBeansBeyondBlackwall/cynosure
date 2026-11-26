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
            .filter(|e| e.source.starts_with("assignment-followup:approval:"))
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
    assert!(card.text.contains("не просрочено"));
    assert!(card.text.contains("Условие срока не прояснено"));
    assert!(card.text.contains("The artwork date depends on approval."));
    assert!(card.text.contains(MAIL));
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
