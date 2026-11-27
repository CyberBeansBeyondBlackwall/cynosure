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
    let day_url = format!("{url}/chat/day");
    let before = client.get(&day_url).send().await.unwrap();
    assert_eq!(before.status(), reqwest::StatusCode::NOT_FOUND);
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
    // `/день` reads the same widget afresh; the collector does not group.
    let fresh: cynosure_contract::chat::ChatDay = client
        .get(&day_url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!((fresh.date.as_str(), &fresh.day), ("2026-12-08", &day));
    assert!(fresh.day_groups.is_empty());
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
        titles: Default::default(),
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scheduled_chat_keeps_one_authority_per_page_and_reports_only_windowed_receipts() {
    use cynosure_contract::chat::{ChatBody, ChatLink, DecisionState, plain};

    let friday = at("2026-12-11T08:30:00+03:00");
    let monday = at("2026-12-14T08:30:00+03:00");
    let clock = Arc::new(TestClock(AtomicI64::new(friday.timestamp_millis() - 1000)));
    std::fs::create_dir_all("tmp").unwrap();
    let dir = tempfile::tempdir_in("tmp").unwrap();
    let storage = UserStorage::new(dir.path().join("chat-digest.sqlite"), clock.clone())
        .unwrap()
        .with_scheduler(
            scheduler::Config::new("Europe/Moscow", [(EVENT.into(), Some(flow()))].into()).unwrap(),
        );
    let host = UserHost::open(&storage, Arc::new(NoModel), |_| Ok(())).unwrap();
    let ask = |name: &'static str| {
        let host = &host;
        async move {
            let run = RunId(name.into());
            host.start(
                run.clone(),
                manual(crate::web_ask::registration().key),
                Start::Manual(
                    [(
                        "draft".into(),
                        crate::web_ask::draft_value(api::MessageDraft {
                            recipient: "Fixture recipient".into(),
                            text: name.into(),
                        }),
                    )]
                    .into(),
                ),
            )
            .await
            .unwrap();
            assert!(matches!(
                host.poll_run(&run).await.unwrap().status,
                Status::AwaitingReply { .. }
            ));
        }
    };
    let create = RunId("weekday-schedule".into());
    host.start(
        create.clone(),
        manual(NodeKey {
            plugin: scheduler::PLUGIN.into(),
            name: "create".into(),
        }),
        Start::Manual(
            [
                ("event".into(), Value::Text(EVENT.into())),
                ("expression".into(), Value::Text("30 8 * * 1-5".into())),
            ]
            .into(),
        ),
    )
    .await
    .unwrap();
    let drive = || {
        tokio::spawn({
            let host = host.clone();
            async move { host.drive().await }
        })
    };
    let history = || host.chat.history(None, 100).unwrap().messages;
    let morning = |date: &'static str| async move {
        wait(|| async {
            history()
                .into_iter()
                .find(|m| matches!(&m.body, ChatBody::Morning { date: d, .. } if d == date))
        })
        .await
    };
    ask("Already-published review").await;
    let driver = drive();
    let original = wait(|| async {
        history()
            .into_iter()
            .find(|m| matches!(m.body, ChatBody::Decisions { .. }))
    })
    .await;
    let original_link = ChatLink {
        message: original.id,
        page: Some(original.body.pages()[0].id),
    };
    wait(|| async {
        matches!(
            host.status(&create).await.unwrap(),
            Status::Completed { .. }
        )
        .then_some(())
    })
    .await;
    clock.0.store(friday.timestamp_millis(), Ordering::Relaxed);
    let first = morning("2026-12-11").await;
    assert!(
        matches!(first.body, ChatBody::Morning { pages, done, .. } if pages == original.body.pages() && done.is_empty())
    );
    driver.abort();
    let _ = driver.await;

    // Both reviews are already live at the owner but have never been projected.
    ask("First unpublished review").await;
    ask("Second unpublished review").await;
    assert_eq!(history().len(), 2);
    let receipt = |id: &str, time| CompletedEffect {
        evidence: None,

        id: format!("fixture/{id}"),
        completed_at_ms: time,
        action: plain(id),
        reason: plain("Matched the user's opted-in rule"),
        rule: RuleProvenance {
            id: "fixture-rule".into(),
            revision: "7".into(),
            label: "Use the opted-in rule".into(),
        },
    };
    for (id, time) in [
        ("Previous boundary", friday.timestamp_millis()),
        ("Weekend completion", friday.timestamp_millis() + 1),
        ("Weekend completion", friday.timestamp_millis() + 1),
        ("Current boundary", monday.timestamp_millis()),
        ("After scheduled time", monday.timestamp_millis() + 1),
    ] {
        record_completed_effect(&host, &receipt(id, time))
            .await
            .unwrap();
    }
    // Wake later. The effect window still ends at the scheduled instant.
    clock
        .0
        .store(monday.timestamp_millis() + 60_000, Ordering::Relaxed);
    let driver = drive();
    let current = morning("2026-12-14").await;
    assert_eq!(history().len(), 3);
    let ChatBody::Morning { pages, done, .. } = &current.body else {
        unreachable!()
    };
    assert_eq!(pages.len(), 3);
    assert!(pages.iter().all(|p| p.state == DecisionState::Pending));
    let mut drafts = pages
        .iter()
        .map(|p| p.card.draft.as_ref().unwrap().text.as_str())
        .collect::<Vec<_>>();
    drafts.sort_unstable();
    assert_eq!(
        drafts,
        [
            "Already-published review",
            "First unpublished review",
            "Second unpublished review"
        ]
    );
    assert_eq!(
        done.iter().map(|d| d.action.clone()).collect::<Vec<_>>(),
        [plain("Weekend completion"), plain("Current boundary")]
    );
    assert_eq!(done[0].reason, plain("Matched the user's opted-in rule"));
    assert_eq!(done[0].rule, "Use the opted-in rule");

    ask("Later review").await;
    let later = wait(|| async {
        history()
            .into_iter()
            .find(|m| m.id != original.id && matches!(m.body, ChatBody::Decisions { .. }))
    })
    .await;
    assert_eq!(later.body.pages().len(), 1);
    let after = history();
    assert_eq!(after.len(), 4);
    assert_eq!(
        after.iter().find(|m| m.id == current.id).unwrap().body,
        current.body
    );
    for origin in [original.id, first.id] {
        assert!(
            after
                .iter()
                .find(|m| m.id == origin)
                .unwrap()
                .body
                .pages()
                .is_empty()
        );
    }
    assert_eq!(host.chat.history(None, 100).unwrap().pending_count, 4);
    let first_link = ChatLink {
        message: first.id,
        ..original_link
    };
    let wrong = ChatLink {
        message: later.id,
        ..original_link
    };
    assert!(host.chat.get(wrong).unwrap().is_none());
    driver.abort();
    let _ = driver.await;
    drop(host);
    let reopened = UserHost::open(&storage, Arc::new(NoModel), |_| Ok(())).unwrap();
    for old in [original_link, first_link] {
        let found = reopened.chat.get(old).unwrap().unwrap();
        assert_eq!(found.id, current.id);
        assert_eq!(found.body.pages()[0], original.body.pages()[0]);
    }
    let bound = reopened.chat.authorities().unwrap();
    assert_eq!(bound.len(), 4);
    let entry = bound
        .into_iter()
        .find(|(link, _, _)| link.page == original_link.page)
        .unwrap();
    assert_eq!(entry.0.message, current.id);
    assert_eq!(entry.2, DecisionState::Pending);
}
