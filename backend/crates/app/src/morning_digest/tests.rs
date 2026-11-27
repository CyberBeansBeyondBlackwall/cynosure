use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};

use chrono::{DateTime, NaiveDate, Utc};
use cynosure_contract::{
    channel::RunId,
    clock::Clock,
    slot::{Slot, SlotChange},
    types::{Bindings, Value},
};
use cynosure_flow_executor::{Start, Status};

use super::*;
use crate::{MockUser, NoModel, UserStorage, api, router};

fn at(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().to_utc()
}

#[test]
fn midnight_uses_civil_day_length_including_a_midnight_gap() {
    let zone: Tz = "America/New_York".parse().unwrap();
    for (day, hours) in [("2026-03-08", 23), ("2026-11-01", 25)] {
        let date: NaiveDate = day.parse().unwrap();
        let a = collect::midnight(zone, date).unwrap();
        let b = collect::midnight(zone, date.succ_opt().unwrap()).unwrap();
        assert_eq!((b - a).num_hours(), hours);
    }
    let gap = collect::midnight(
        "America/Sao_Paulo".parse().unwrap(),
        "2018-11-04".parse().unwrap(),
    )
    .unwrap();
    assert_eq!(gap, at("2018-11-04T03:00:00Z"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scheduled_digest_counts_exact_boundaries_and_exposes_live_choices() {
    let zone = "Europe/Moscow";
    let clock = Arc::new(TestClock(AtomicI64::new(
        at("2026-12-08T08:29:58+03:00").timestamp_millis(),
    )));
    std::fs::create_dir_all("tmp").unwrap();
    let dir = tempfile::tempdir_in("tmp").unwrap();
    let storage = UserStorage::new(dir.path().join("digest.sqlite"), clock.clone())
        .unwrap()
        .with_scheduler(
            scheduler::Config::new(zone, [(EVENT.into(), Some(flow()))].into()).unwrap(),
        );
    let host = UserHost::open(&storage, Arc::new(NoModel), |_| Ok(())).unwrap();
    host.memory
        .put_source("fixture", "Synthetic calendar and structure")
        .unwrap();
    for (title, start, end) in [
        (
            "Ends at local midnight",
            "2026-12-07T23:00:00+03:00",
            "2026-12-08T00:00:00+03:00",
        ),
        (
            "Overlaps midnight",
            "2026-12-07T23:00:00+03:00",
            "2026-12-08T01:00:00+03:00",
        ),
        (
            "Starts at local midnight",
            "2026-12-08T00:00:00+03:00",
            "2026-12-08T00:30:00+03:00",
        ),
        (
            "Starts next day at midnight",
            "2026-12-09T00:00:00+03:00",
            "2026-12-09T00:30:00+03:00",
        ),
    ] {
        let entity = host.memory.reserve_entity("fixture", title).unwrap();
        host.memory
            .apply_trusted_slot(
                "fixture",
                SlotChange::Set {
                    entity,
                    name: "meeting".try_into().unwrap(),
                    slot: Slot {
                        type_id: "Meeting".into(),
                        value: Value::Record(
                            [
                                ("summary".into(), Value::Text(title.into())),
                                ("start".into(), Value::Time(start.into())),
                                ("end".into(), Value::Time(end.into())),
                            ]
                            .into(),
                        ),
                    },
                },
            )
            .unwrap();
    }
    let mut questions = vec![];
    for tag in ["a", "b", "c", "d"] {
        let entity = host.memory.reserve_entity("fixture", tag).unwrap();
        questions.push(
            host.memory
                .proposal_writer()
                .unwrap()
                .propose_tag("fixture", &entity, tag)
                .unwrap()
                .to_string(),
        );
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api", listener.local_addr().unwrap());
    let app = router(
        MockUser::new("digest-test".into(), host.clone())
            .with_time_zone(zone.into())
            .unwrap(),
        PathBuf::from("missing-test-web"),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let driver = tokio::spawn({
        let host = host.clone();
        async move { host.drive().await }
    });
    let client = reqwest::Client::new();
    let inbox = || async {
        client
            .get(format!("{url}/inbox?after={}", questions[1]))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<api::Inbox>()
            .await
            .unwrap()
    };
    assert!(inbox().await.morning_digest.is_none());
    let create = RunId("create-digest-test".into());
    host.start(
        create.clone(),
        manual(NodeKey {
            plugin: scheduler::PLUGIN.into(),
            name: "create".into(),
        }),
        Start::Manual(Bindings::from([
            ("event".into(), Value::Text(EVENT.into())),
            ("expression".into(), Value::Text("30 8 * * 1-5".into())),
        ])),
    )
    .await
    .unwrap();
    wait(|| async {
        matches!(
            host.status(&create).await.unwrap(),
            Status::Completed { .. }
        )
        .then_some(())
    })
    .await;
    clock.0.store(
        at("2026-12-08T08:29:59+03:00").timestamp_millis(),
        Ordering::Relaxed,
    );
    assert!(inbox().await.morning_digest.is_none());
    clock.0.store(
        at("2026-12-08T08:30:00+03:00").timestamp_millis(),
        Ordering::Relaxed,
    );
    let shown = wait(|| async {
        let shown = inbox().await;
        shown.morning_digest.is_some().then_some(shown)
    })
    .await;
    let day = shown.morning_digest.unwrap();
    assert_eq!(day.scheduled_at, "2026-12-08T05:30:00+00:00");
    assert_eq!(day.date, "2026-12-08");
    assert_eq!(
        day.meetings
            .iter()
            .map(|m| m.title.as_str())
            .collect::<Vec<_>>(),
        ["Overlaps midnight", "Starts at local midnight"]
    );
    assert_eq!(day.meetings_since_yesterday, 3);
    assert_eq!(
        shown
            .digest_questions
            .iter()
            .map(|q| &q.event)
            .collect::<Vec<_>>(),
        questions[..3].iter().collect::<Vec<_>>()
    );
    let morning = wait(|| async {
        host.chat
            .history(None, 100)
            .unwrap()
            .messages
            .into_iter()
            .find(|msg| matches!(msg.body, cynosure_contract::chat::ChatBody::Morning { .. }))
    })
    .await;
    let cynosure_contract::chat::ChatBody::Morning { date, day, .. } = morning.body else {
        unreachable!()
    };
    assert_eq!(date, "2026-12-08");
    assert_eq!(day.len(), 2);
    assert!(host.chat.changes(0, 100).unwrap().iter().any(|c| {
        c.notification
            .as_ref()
            .is_some_and(|n| n.target.message == morning.id)
    }));
    let q = &shown.digest_questions[0];
    let response = client.post(format!("{url}/decisions"))
        .json(&serde_json::json!({"kind":"structure", "event":q.event, "key":q.choices[0].key, "target":null}))
        .send().await.unwrap();
    assert!(response.status().is_success(), "{}", response.status());
    let next = inbox().await;
    assert_eq!(
        next.digest_questions
            .iter()
            .map(|q| &q.event)
            .collect::<Vec<_>>(),
        questions[1..].iter().collect::<Vec<_>>()
    );
    driver.abort();
    server.abort();
}

fn manual(key: NodeKey) -> Flow {
    Flow {
        trigger: Trigger::Manual,
        entry: "entry".into(),
        nodes: [(
            "entry".into(),
            Node::Plugin {
                node: key,
                add_approval: false,
                overrides: vec![],
            },
        )]
        .into(),
        control_edges: Default::default(),
        data_edges: vec![],
    }
}

struct TestClock(AtomicI64);
impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::Relaxed)
    }
}

async fn wait<T, F: Future<Output = Option<T>>>(mut poll: impl FnMut() -> F) -> T {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(value) = poll().await {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap()
}
