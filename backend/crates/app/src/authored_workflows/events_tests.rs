use std::{
    path::PathBuf,
    sync::atomic::{AtomicI64, Ordering},
};

use cynosure_contract::{
    ContractFuture,
    chat::{ChatAnswer, ChatPageRevision},
    clock::Clock,
    flow::{ControlEdge, ControlRoute, DataEdge, Flow, Node, PortRef},
    think::{Think, ThinkRequest, ThinkSpec},
    types::{Type, Value},
};
use cynosure_flow_executor::{
    Status,
    checker::{Capability, Effect},
};

use super::*;
use crate::{
    UserStorage, mail, scheduler,
    workflow_repo::{ChatChange, WriteOutcome, WriteRequest},
};

const ACTOR: &str = "test-owner";
const NAME: &str = "chat-only";
const APPROVED: &str = "approved-fixture-effect";

#[derive(Default)]
struct TestClock(AtomicI64);
impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

struct FakeThink;
impl Think for FakeThink {
    fn think(&self, req: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move { Ok(Value::Text(req.spec.task)) })
    }
}

fn setup(clock: Arc<TestClock>) -> (tempfile::TempDir, UserStorage) {
    let scratch = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../tmp");
    std::fs::create_dir_all(&scratch).unwrap();
    let dir = tempfile::tempdir_in(scratch.canonicalize().unwrap()).unwrap();
    let git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|p| p.join("git"))
        .find(|p| p.is_absolute() && p.is_file())
        .unwrap();
    let storage = UserStorage::new(dir.path().join("user.sqlite"), clock)
        .unwrap()
        .with_workflow_repo(
            ACTOR.into(),
            &git,
            [(
                notify(),
                Capability {
                    effect: Effect::Ordinary,
                    approval_supported: false,
                    slot_command_supported: false,
                    wait: None,
                },
            )]
            .into(),
        )
        .unwrap();
    (dir, storage)
}

fn open(storage: &UserStorage, with_mail: bool) -> Arc<UserHost> {
    UserHost::open(storage, Arc::new(FakeThink), |channels| {
        if with_mail {
            mail::register(channels)?;
        }
        Ok(())
    })
    .unwrap()
}

fn notify() -> cynosure_contract::plugin::NodeKey {
    cynosure_contract::plugin::NodeKey {
        plugin: "web".into(),
        name: "notify".into(),
    }
}

fn flow(plugin: &str, event: &str, schema: Type, message: &str) -> Flow {
    Flow {
        title: None,
        trigger: Trigger::PluginEvent {
            plugin: plugin.into(),
            event: event.into(),
        },
        entry: "message".into(),
        nodes: [
            (
                "message".into(),
                Node::Think {
                    spec: ThinkSpec {
                        effort: None,
                        task: message.into(),
                        inputs: [("event".into(), schema)].into(),
                        response: Type::Text,
                    },
                },
            ),
            (
                "chat".into(),
                Node::Plugin {
                    node: notify(),
                    add_approval: false,
                    overrides: vec![],
                },
            ),
        ]
        .into(),
        control_edges: [(
            "show".into(),
            ControlEdge {
                from: "message".into(),
                to: "chat".into(),
                route: ControlRoute::Next,
            },
        )]
        .into(),
        data_edges: vec![DataEdge {
            from: PortRef {
                node: "message".into(),
                port: "result".into(),
            },
            to: PortRef {
                node: "chat".into(),
                port: "message".into(),
            },
            on: None,
        }],
        titles: Default::default(),
    }
}

fn write(host: &UserHost, doc: String) -> WriteOutcome {
    host.write_workflow(
        WriteRequest {
            name: NAME.parse().unwrap(),
            new_string: doc,
            old_string: None,
        },
        &ChatChange::from_trusted_chat("test:1", "Synthetic chat-only rule").unwrap(),
    )
    .unwrap()
}

fn save(host: &UserHost, flow: Flow) -> WorkflowVersion {
    let WriteOutcome::Checked { commit, .. } = write(host, serde_json::to_string(&flow).unwrap())
    else {
        panic!("unadmitted fixture")
    };
    WorkflowVersion {
        name: NAME.into(),
        commit: commit.to_string(),
    }
}

async fn yes(host: &UserHost, actor: &str, link: ChatLink) -> Result<bool> {
    host.decide_workflow(
        actor,
        ChatDecision {
            target: ChatPageRevision {
                message: link.message,
                page: link.page.unwrap(),
                revision: 1,
            },
            answer: ChatAnswer::Yes,
        },
    )
    .await
}

fn mail_value() -> Value {
    let Type::Record(fields) = mail::received_schema() else {
        unreachable!()
    };
    Value::Record(
        fields
            .into_iter()
            .map(|(key, ty)| {
                (
                    key,
                    if ty == Type::Time {
                        Value::Time("2026-01-01T00:00:00Z".into())
                    } else {
                        Value::Text("test".into())
                    },
                )
            })
            .collect(),
    )
}

fn mail_flow(message: &str) -> Flow {
    flow(
        mail::PLUGIN,
        mail::RECEIVED,
        mail::received_schema(),
        message,
    )
}

async fn runs(host: &UserHost) -> Vec<RunId> {
    host.executor
        .runs()
        .await
        .unwrap()
        .into_iter()
        .filter(|run| run.0.starts_with("authored/event/"))
        .collect()
}

fn notices(host: &UserHost, message: &str) -> usize {
    host.chat
        .history(None, 128)
        .unwrap()
        .messages
        .iter()
        .filter(|m| {
            matches!(
                m.body,
                cynosure_contract::chat::ChatBody::Service { .. }
                    | cynosure_contract::chat::ChatBody::Assistant { .. }
            ) && serde_json::to_string(&m.body).unwrap().contains(message)
        })
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trusted_mail_starts_once_on_the_reviewed_commit_and_finishes_after_disable() {
    let (_dir, storage) = setup(Arc::new(TestClock::default()));
    let host = open(&storage, true);
    let other = open(&storage, true);
    let endpoint = mail::register(&mut storage.open_channels().unwrap()).unwrap();
    let a = save(&host, mail_flow(APPROVED));
    endpoint
        .publish_event(mail::RECEIVED.into(), None, mail_value())
        .await
        .unwrap();
    host.drive_once().await;
    assert!(runs(&host).await.is_empty());
    let card = host.propose_workflow(a.clone(), None).await.unwrap();
    let b = save(&host, mail_flow("newer-unreviewed-effect"));
    assert_ne!(a, b);
    assert!(matches!(
        write(&host, "not json".into()),
        WriteOutcome::Invalid { .. }
    ));
    endpoint
        .publish_event(mail::RECEIVED.into(), None, mail_value())
        .await
        .unwrap();
    assert!(yes(&host, "other-owner", card).await.is_err());
    host.drive_once().await;
    assert!(runs(&host).await.is_empty());
    assert_eq!(notices(&host, APPROVED), 0);
    assert!(yes(&host, ACTOR, card).await.unwrap());
    assert!(
        host.start_authored_manual(NAME, Bindings::new())
            .await
            .is_err()
    );
    host.dispatch_authored_events().await.unwrap();
    assert!(runs(&host).await.is_empty()); // Neither pre-Yes event is live.

    assert!(
        endpoint
            .publish_event(mail::RECEIVED.into(), None, Value::Bool(true))
            .await
            .is_err()
    );
    assert!(
        endpoint
            .publish_event("unknown".into(), None, mail_value())
            .await
            .is_err()
    );
    endpoint
        .publish_event(
            mail::RECEIVED.into(),
            Some(RunId("unrelated-run".into())),
            mail_value(),
        )
        .await
        .unwrap();
    let seq = endpoint
        .publish_event(mail::RECEIVED.into(), None, mail_value())
        .await
        .unwrap();
    let (a_tick, b_tick) = tokio::join!(
        host.dispatch_authored_events(),
        other.dispatch_authored_events()
    );
    a_tick.unwrap();
    b_tick.unwrap();
    let [run] = runs(&host).await.try_into().unwrap();
    assert!(run.0.ends_with(&format!("/{seq}")));
    assert_eq!(
        host.authored_run_version(&run).await.unwrap(),
        Some(a.clone())
    );
    assert!(matches!(
        host.status(&run).await.unwrap(),
        Status::Ready { .. }
    ));
    drop(other);
    drop(host);

    let host = open(&storage, true);
    host.dispatch_authored_events().await.unwrap();
    assert_eq!(runs(&host).await, std::slice::from_ref(&run));
    let revision = host.workflow_rules(ACTOR).unwrap().remove(0).revision;
    host.update_workflow_rule(
        ACTOR,
        WorkflowRuleUpdate::Disable {
            name: NAME.into(),
            revision,
        },
    )
    .await
    .unwrap();
    endpoint
        .publish_event(mail::RECEIVED.into(), None, mail_value())
        .await
        .unwrap();
    for _ in 0..5 {
        host.drive_once().await;
    }
    assert_eq!(runs(&host).await, std::slice::from_ref(&run));
    assert!(matches!(
        host.status(&run).await.unwrap(),
        Status::Completed { .. }
    ));
    assert_eq!(
        host.authored_run_version(&run).await.unwrap(),
        Some(a.clone())
    );
    assert_eq!(notices(&host, APPROVED), 1);
    assert_eq!(notices(&host, "newer-unreviewed-effect"), 0);

    let revision = host.workflow_rules(ACTOR).unwrap().remove(0).revision;
    host.update_workflow_rule(
        ACTOR,
        WorkflowRuleUpdate::Restore {
            name: NAME.into(),
            revision,
            commit: a.commit.clone(),
        },
    )
    .await
    .unwrap();
    host.dispatch_authored_events().await.unwrap();
    assert_eq!(runs(&host).await, [run]); // Disabled backlog isn't run on restore.
    endpoint
        .publish_event(mail::RECEIVED.into(), None, mail_value())
        .await
        .unwrap();
    for _ in 0..5 {
        host.drive_once().await;
    }
    assert_eq!(runs(&host).await.len(), 2);
    assert_eq!(notices(&host, APPROVED), 2);
}

#[tokio::test]
async fn a_concurrent_disable_rejects_a_reserved_but_uncommitted_event_start() {
    let (_dir, storage) = setup(Arc::new(TestClock::default()));
    let driver = open(&storage, true);
    let profile = open(&storage, true);
    let version = save(&driver, mail_flow(APPROVED));
    let card = driver
        .propose_workflow(version.clone(), None)
        .await
        .unwrap();
    yes(&profile, ACTOR, card).await.unwrap();
    let rule = profile.workflow_rules(ACTOR).unwrap().remove(0);
    let activation = rule.revision.parse().unwrap();
    let reader = crate::chat::event_reader(activation);
    let endpoint = mail::register(&mut storage.open_channels().unwrap()).unwrap();
    let sequence = endpoint
        .publish_event(mail::RECEIVED.into(), None, mail_value())
        .await
        .unwrap();
    let run = RunId(format!("{reader}/{sequence}"));
    driver
        .chat
        .reserve_workflow_event(ACTOR, activation, &run, &version)
        .unwrap();
    profile
        .update_workflow_rule(
            ACTOR,
            WorkflowRuleUpdate::Disable {
                name: NAME.into(),
                revision: rule.revision,
            },
        )
        .await
        .unwrap();
    let err = driver
        .executor
        .start(
            run.clone(),
            mail_flow(APPROVED),
            Start::SelectedPluginEvent {
                reader: reader.clone(),
                sequence,
            },
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("authored activation is no longer current"),
        "{err}"
    );
    assert_eq!(
        driver
            .journal
            .cursor(CursorKey {
                reader,
                stream: StreamKey {
                    plugin: mail::PLUGIN.into(),
                    direction: Direction::Inbound
                }
            })
            .await
            .unwrap(),
        0
    );
    assert!(driver.authored_run_version(&run).await.unwrap().is_none());
    assert!(runs(&driver).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authored_scheduler_routes_only_an_installed_named_occurrence() {
    let clock = Arc::new(TestClock::default());
    let (dir, storage) = setup(clock.clone());
    let storage = storage.with_scheduler(
        scheduler::Config::new(
            "UTC",
            [("daily".into(), None), ("unrelated".into(), None)].into(),
        )
        .unwrap(),
    );
    let host = open(&storage, false);
    let schema = Type::Record(
        [
            ("schedule_id".into(), Type::Text),
            ("scheduled_at".into(), Type::Time),
        ]
        .into(),
    );
    let doc = |event| {
        flow(
            scheduler::PLUGIN,
            event,
            schema.clone(),
            "scheduler-chat-effect",
        )
    };
    assert!(matches!(
        write(&host, serde_json::to_string(&doc("undeclared")).unwrap()),
        WriteOutcome::Invalid { .. }
    ));
    let v = save(&host, doc("daily"));
    let card = host.propose_workflow(v.clone(), None).await.unwrap();
    assert!(yes(&host, ACTOR, card).await.unwrap());
    // Seed schedule state; the real scheduler publishes and advances both
    // occurrences in the journal. No synthetic journal injection for this path.
    rusqlite::Connection::open(dir.path().join("user.sqlite")).unwrap().execute_batch(
        "INSERT INTO scheduler_schedules (id,expression,event,time_zone,next_ms) VALUES ('a','* * * * *','unrelated','UTC',60000),('b','* * * * *','daily','UTC',60000)"
    ).unwrap();
    clock.0.store(60_000, Ordering::SeqCst);
    for _ in 0..5 {
        host.drive_once().await;
    }
    let [run] = runs(&host).await.try_into().unwrap();
    assert!(matches!(
        host.status(&run).await.unwrap(),
        Status::Completed { .. }
    ));
    assert_eq!(host.authored_run_version(&run).await.unwrap(), Some(v));
    assert_eq!(notices(&host, "scheduler-chat-effect"), 1);
}

#[tokio::test]
async fn scenario_history_survives_reload_and_only_a_checked_new_revision_can_revert() {
    use super::scenarios::ScenarioAction;

    let (_dir, storage) = setup(Arc::new(TestClock::default()));
    let host = open(&storage, true);
    let first = save(&host, mail_flow("private-fixture-prompt-one"));
    let link = host.propose_workflow(first.clone(), None).await.unwrap();
    assert!(host.scenario_changes(ACTOR).unwrap().is_empty());
    yes(&host, ACTOR, link).await.unwrap();
    let same = host.propose_workflow(first.clone(), None).await.unwrap();
    yes(&host, ACTOR, same).await.unwrap();
    let events = host.scenario_changes(ACTOR).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].action, ScenarioAction::Added);
    assert!(host.scenario_changes("other").is_err());
    let first_rev = events[0].revision.parse().unwrap();
    assert!(host.scenario_viewed("other", first_rev).is_err());
    host.scenario_viewed(ACTOR, first_rev).unwrap();
    let next = save(&host, mail_flow("private-fixture-prompt-two"));
    let link = host.propose_workflow(next.clone(), None).await.unwrap();
    yes(&host, ACTOR, link).await.unwrap();
    drop(host);

    // Missing host registration makes the historical target inadmissible.
    let missing = open(&storage, false);
    let changes = missing.scenario_changes(ACTOR).unwrap();
    assert_eq!(changes.len(), 2);
    assert_eq!(changes[1].action, ScenarioAction::Edited);
    assert!(changes[0].viewed && !changes[0].latest);
    assert!(!changes[1].viewed && changes[1].latest);
    let latest = changes[1].revision.clone();
    let revert = |revision| WorkflowRuleUpdate::Revert {
        name: NAME.into(),
        revision,
    };
    assert!(
        missing
            .update_workflow_rule(ACTOR, revert(latest.clone()))
            .await
            .is_err()
    );
    assert_eq!(missing.scenario_changes(ACTOR).unwrap().len(), 2);
    drop(missing);

    let host = open(&storage, true);
    assert!(host.scenario_detail(ACTOR, first_rev).is_err());
    assert!(
        host.update_workflow_rule(ACTOR, revert(changes[0].revision.clone()))
            .await
            .is_err()
    );
    let shown = host
        .scenario_detail(ACTOR, latest.parse().unwrap())
        .unwrap();
    assert!(
        shown
            .current
            .graph
            .as_ref()
            .unwrap()
            .steps
            .iter()
            .any(|s| s.changed)
    );
    assert!(
        !serde_json::to_string(&shown)
            .unwrap()
            .contains("private-fixture-prompt")
    );
    host.update_workflow_rule(ACTOR, revert(latest))
        .await
        .unwrap();
    let changes = host.scenario_changes(ACTOR).unwrap();
    assert_eq!(changes.len(), 3);
    assert_eq!(changes[2].action, ScenarioAction::Edited);
    assert!(!changes[1].latest && changes[2].latest && changes[2].enabled);
    let rules = host.workflow_rules(ACTOR).unwrap();
    assert_eq!(rules[0].version, first);
    let revision = rules[0].revision.clone();
    host.update_workflow_rule(
        ACTOR,
        WorkflowRuleUpdate::Disable {
            name: NAME.into(),
            revision,
        },
    )
    .await
    .unwrap();
    let changes = host.scenario_changes(ACTOR).unwrap();
    assert_eq!(changes.len(), 4);
    assert_eq!(changes[3].action, ScenarioAction::Disabled);
    assert!(changes[3].latest && !changes[3].enabled);
    host.update_workflow_rule(ACTOR, revert(changes[3].revision.clone()))
        .await
        .unwrap();
    let changes = host.scenario_changes(ACTOR).unwrap();
    assert_eq!(changes.len(), 5);
    assert_eq!(changes[4].action, ScenarioAction::Enabled);
    assert!(changes[4].latest && changes[4].enabled);
}
