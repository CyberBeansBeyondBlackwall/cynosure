use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
};

use chrono::DateTime;
use cynosure_contract::{
    ContractFuture,
    channel::{Direction, Payload, StreamKey},
    clock::Clock,
    flow::Node,
    journal::Journal,
    plugin::NodeKey,
    think::{Think, ThinkRequest, ThinkSpec},
    types::{Bindings, Ports, Type, Value},
};
use cynosure_flow_executor::Status;
use rusqlite::Connection;

use super::*;
use crate::{NoModel, UserHost, UserStorage};

#[derive(Default)]
struct MockClock(AtomicI64);
impl MockClock {
    fn set(&self, at: &str) {
        self.0.store(
            DateTime::parse_from_rfc3339(at).unwrap().timestamp_millis(),
            Ordering::Relaxed,
        );
    }
}
impl Clock for MockClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::Relaxed)
    }
}

struct Echo;
impl Think for Echo {
    fn think(&self, mut request: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move { Ok(request.inputs.remove("event").unwrap()) })
    }
}

fn one_node(trigger: Trigger, node: Node) -> Flow {
    Flow {
        title: None,
        trigger,
        entry: "entry".into(),
        nodes: [("entry".into(), node)].into(),
        control_edges: BTreeMap::new(),
        data_edges: vec![],
        titles: Default::default(),
    }
}

fn setup(path: &Path, clock: Arc<MockClock>) -> Arc<UserHost> {
    let event_type = Type::Record(Ports::from([
        ("schedule_id".into(), Type::Text),
        ("scheduled_at".into(), Type::Time),
    ]));
    let flow = one_node(
        Trigger::PluginEvent {
            plugin: PLUGIN.into(),
            event: "morning".into(),
        },
        Node::Think {
            spec: ThinkSpec {
                effort: None,
                task: "Echo the scheduler event".into(),
                inputs: [("event".into(), event_type.clone())].into(),
                response: event_type,
            },
        },
    );
    let config = Config::new(
        "Europe/Moscow",
        BTreeMap::from([("morning".into(), Some(flow)), ("unbound".into(), None)]),
    )
    .unwrap();
    let storage = UserStorage::new(path, clock)
        .unwrap()
        .with_scheduler(config);
    UserHost::open(&storage, Arc::new(Echo), |_| Ok(())).unwrap()
}

async fn command(host: &UserHost, run: &str, node: &str, inputs: Bindings) -> Status {
    let run = RunId(run.into());
    let flow = one_node(
        Trigger::Manual,
        Node::Plugin {
            node: NodeKey {
                plugin: PLUGIN.into(),
                name: node.into(),
            },
            add_approval: false,
            overrides: vec![],
        },
    );
    host.start(run.clone(), flow, Start::Manual(inputs))
        .await
        .unwrap();
    host.poll_run(&run).await.unwrap();
    host.tick_scheduler().await.unwrap();
    // A run may first have to advance past other inbound events and results.
    loop {
        let step = host.poll_run(&run).await.unwrap();
        if !matches!(step.status, Status::AwaitingReply { .. }) {
            return step.status;
        }
        assert!(
            step.progressed,
            "scheduler did not return a result for {:?}",
            run
        );
    }
}

fn completed(status: Status) -> Bindings {
    let Status::Completed { outputs } = status else {
        panic!("expected completed, got {status:?}")
    };
    outputs
}

fn spec(expression: &str, event: &str) -> Bindings {
    [
        ("expression".into(), Value::Text(expression.into())),
        ("event".into(), Value::Text(event.into())),
    ]
    .into()
}

fn schedule(status: Status) -> Bindings {
    let Value::Record(fields) = completed(status).remove("schedule").unwrap() else {
        panic!("expected schedule record")
    };
    fields
}

async fn occurrences(host: &UserHost) -> Vec<(u64, String, Bindings)> {
    host.journal
        .read_after(
            StreamKey {
                plugin: PLUGIN.into(),
                direction: Direction::Inbound,
            },
            0,
            1000,
        )
        .await
        .unwrap()
        .into_iter()
        .filter_map(|record| match record.payload {
            Payload::Event {
                event,
                run: None,
                value: Value::Record(data),
            } => Some((record.sequence, event, data)),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn moscow_weekdays_and_restart_catch_up_in_order_and_launch_stub_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("user.sqlite");
    let clock = Arc::new(MockClock::default());
    clock.set("2026-12-04T08:29:59+03:00"); // Friday
    let host = setup(&path, clock.clone());
    host.tick_scheduler().await.unwrap();
    assert!(occurrences(&host).await.is_empty());
    assert_eq!(
        completed(command(&host, "initial", "list", Bindings::new()).await)["schedules"],
        Value::List(vec![])
    );
    let morning =
        schedule(command(&host, "weekday", "create", spec("30 8 * * 1-5", "morning")).await);
    let unbound =
        schedule(command(&host, "second", "create", spec("45 8 * * 1-5", "unbound")).await);
    assert_eq!(morning["time_zone"], Value::Text("Europe/Moscow".into()));
    assert_eq!(
        morning["next_at"],
        Value::Time("2026-12-04T05:30:00Z".into())
    );
    assert!(occurrences(&host).await.is_empty());
    clock.set("2026-12-04T08:30:00+03:00");
    host.tick_scheduler().await.unwrap();
    assert_eq!(occurrences(&host).await.len(), 1);
    clock.set("2026-12-04T08:46:00+03:00");
    host.tick_scheduler().await.unwrap();
    assert_eq!(occurrences(&host).await.len(), 2);
    clock.set("2026-12-06T23:59:59+03:00");
    host.tick_scheduler().await.unwrap();
    assert_eq!(occurrences(&host).await.len(), 2);
    drop(host);

    clock.set("2026-12-10T08:30:00+03:00"); // Thursday after multiple missed weekdays
    let host = setup(&path, clock.clone());
    host.tick_scheduler().await.unwrap();
    let published = occurrences(&host).await;
    let expected = [
        ("04", "30"),
        ("04", "45"),
        ("07", "30"),
        ("07", "45"),
        ("08", "30"),
        ("08", "45"),
        ("09", "30"),
        ("09", "45"),
        ("10", "30"),
    ];
    assert_eq!(published.len(), expected.len());
    for ((seq, event, data), (day, minute)) in published.iter().zip(expected) {
        assert_eq!(
            data["scheduled_at"],
            Value::Time(format!("2026-12-{day}T05:{minute}:00Z"))
        );
        let run = RunId(format!("{TRIGGERS}:{seq}"));
        if minute == "30" {
            assert_eq!(event, "morning");
            assert_eq!(data["schedule_id"], morning["schedule_id"]);
            assert_eq!(
                host.poll_run(&run).await.unwrap().status,
                Status::Completed {
                    outputs: [("result".into(), Value::Record(data.clone()))].into(),
                }
            );
        } else {
            assert_eq!(event, "unbound");
            assert_eq!(data["schedule_id"], unbound["schedule_id"]);
            assert!(host.status(&run).await.is_err());
        }
    }
    let runs = host.journal.checkpoint_runs().await.unwrap();
    drop(host);
    let host = setup(&path, clock.clone());
    host.tick_scheduler().await.unwrap();
    clock.set("2026-12-10T08:29:00+03:00");
    host.tick_scheduler().await.unwrap();
    clock.set("2026-12-10T08:30:00+03:00");
    host.tick_scheduler().await.unwrap();
    assert_eq!(occurrences(&host).await, published);
    assert_eq!(host.journal.checkpoint_runs().await.unwrap(), runs);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typed_crud_rejects_invalid_schedules_and_is_scoped_to_the_user_database() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(MockClock::default());
    clock.set("2026-12-07T08:00:00+03:00");
    let host = setup(&dir.path().join("first.sqlite"), clock.clone());
    let other = setup(&dir.path().join("second.sqlite"), clock.clone());
    let disabled = UserHost::open(
        &UserStorage::new(dir.path().join("disabled.sqlite"), clock.clone()).unwrap(),
        Arc::new(NoModel),
        |_| Ok(()),
    )
    .unwrap();
    assert!(
        disabled
            .executor
            .validate_flow(one_node(
                Trigger::Manual,
                Node::Plugin {
                    node: NodeKey {
                        plugin: PLUGIN.into(),
                        name: "list".into()
                    },
                    add_approval: false,
                    overrides: vec![],
                }
            ))
            .is_err()
    );
    for (run, expression, event) in [
        ("six-fields", "0 30 8 * * 1-5", "morning"),
        ("bad-syntax", "30 88 * * 1-5", "morning"),
        ("missing-event", "30 8 * * 1-5", "undeclared"),
    ] {
        assert!(matches!(
            command(&host, run, "create", spec(expression, event)).await,
            Status::Failed { .. }
        ));
    }
    let created =
        schedule(command(&host, "create", "create", spec("30 8 * * 1-5", "morning")).await);
    let id = [("schedule_id".into(), created["schedule_id"].clone())];
    assert!(matches!(
        command(&other, "foreign", "delete", id.clone().into()).await,
        Status::Failed { .. }
    ));
    let changed = schedule(
        command(
            &host,
            "change",
            "change",
            spec("10 9 * * 1-5", "unbound")
                .into_iter()
                .chain(id.clone())
                .collect(),
        )
        .await,
    );
    assert_eq!(changed["schedule_id"], created["schedule_id"]);
    assert_eq!(
        changed["next_at"],
        Value::Time("2026-12-07T06:10:00Z".into())
    );
    assert_eq!(
        completed(command(&host, "list", "list", Bindings::new()).await)["schedules"],
        Value::List(vec![Value::Record(changed)])
    );
    clock.set("2026-12-07T08:30:00+03:00");
    host.tick_scheduler().await.unwrap();
    assert!(occurrences(&host).await.is_empty());
    assert!(completed(command(&host, "delete", "delete", id.into()).await).is_empty());
    clock.set("2026-12-08T10:00:00+03:00");
    host.tick_scheduler().await.unwrap();
    assert!(occurrences(&host).await.is_empty());
    assert_eq!(
        completed(command(&host, "list-empty", "list", Bindings::new()).await)["schedules"],
        Value::List(vec![])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_cursor_write_rolls_back_publication_then_retries_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("user.sqlite");
    let clock = Arc::new(MockClock::default());
    clock.set("2026-12-07T08:00:00+03:00");
    let host = setup(&path, clock.clone());
    schedule(command(&host, "create", "create", spec("30 8 * * 1-5", "morning")).await);
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_advance BEFORE UPDATE OF next_ms ON scheduler_schedules
                      BEGIN SELECT RAISE(ABORT, 'injected scheduler cursor failure'); END;",
    )
    .unwrap();
    clock.set("2026-12-07T08:30:00+03:00");
    assert!(host.tick_scheduler().await.is_err());
    assert!(occurrences(&host).await.is_empty());
    drop(host);
    db.execute_batch("DROP TRIGGER reject_advance").unwrap();
    let host = setup(&path, clock.clone());
    host.tick_scheduler().await.unwrap();
    host.tick_scheduler().await.unwrap();
    let published = occurrences(&host).await;
    assert_eq!(published.len(), 1);
    assert_eq!(
        published[0].2["scheduled_at"],
        Value::Time("2026-12-07T05:30:00Z".into())
    );
}
