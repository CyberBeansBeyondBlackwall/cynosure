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
        )
        .with_morning_model(Arc::new(StubModel));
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
    // `/день` reads the same widget afresh, with the agent's grouping.
    let fresh: cynosure_contract::chat::ChatDay = client
        .get(&day_url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!((fresh.date.as_str(), &fresh.day), ("2026-12-08", &day));
    assert!(!fresh.day_groups.is_empty());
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
        title: None,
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
        )
        .with_morning_model(Arc::new(StubModel));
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

/// A model that answers by call number from the candidates it was sent.
struct ByCall {
    calls: std::sync::Mutex<Vec<String>>,
    seen: std::sync::Mutex<Vec<compose::Candidates>>,
    answer: fn(usize, &compose::Candidates) -> std::result::Result<compose::Filling, &'static str>,
}

impl cynosure_contract::think::Think for ByCall {
    fn think(
        &self,
        request: cynosure_contract::think::ThinkRequest,
    ) -> cynosure_contract::ContractFuture<'_, Value> {
        // Research is not what this model scripts.
        if investigate::is_investigation(&request.spec) {
            return StubModel.think(request);
        }
        Box::pin(async move {
            let candidates = compose::Candidates::decode(&request.inputs)?;
            let call = {
                let mut calls = self.calls.lock().unwrap();
                calls.push(request.spec.task.clone());
                calls.len() - 1
            };
            self.seen.lock().unwrap().push(candidates.clone());
            Ok((self.answer)(call, &candidates)?.encode())
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_step_retries_after_one_delay_notice_and_publishes_its_selection() {
    use compose::{Filling, MeetingPick, TaskKind, TaskPick};
    use cynosure_contract::chat::{ChatBody, MorningTarget};

    let clock = Arc::new(TestClock(AtomicI64::new(
        at("2026-12-10T08:00:00+03:00").timestamp_millis(),
    )));
    std::fs::create_dir_all("tmp").unwrap();
    let dir = tempfile::tempdir_in("tmp").unwrap();
    let model = Arc::new(ByCall {
        calls: Default::default(),
        seen: Default::default(),
        answer: |call, c| {
            let tasks = |all: bool| {
                let mut actions = 0;
                c.tasks
                    .iter()
                    .filter(|t| {
                        t.kind == TaskKind::Mail || {
                            actions += 1;
                            all || actions <= c.task_limit
                        }
                    })
                    .map(|t| TaskPick {
                        id: t.id.clone(),
                        note: (t.kind == TaskKind::Action)
                            .then(|| "Без неё выход новичка сдвинется".into()),
                    })
                    .collect()
            };
            let meetings = |group| {
                c.meetings
                    .iter()
                    .map(|m| MeetingPick {
                        index: m.index,
                        group,
                        note: None,
                    })
                    .collect()
            };
            match call {
                0 => Err("model unavailable"),
                // An invented task and no legend: the checks send it back.
                1 => Ok(Filling {
                    tasks: {
                        let mut all: Vec<_> = tasks(true);
                        all.push(TaskPick {
                            id: "action:invented".into(),
                            note: None,
                        });
                        all
                    },
                    meetings: meetings(0),
                    ..Default::default()
                }),
                _ => Ok(Filling {
                    tasks: tasks(false),
                    groups: vec!["нужны вы".into()],
                    meetings: meetings(0),
                    ..Default::default()
                }),
            }
        },
    });
    let storage = UserStorage::new(dir.path().join("agent.sqlite"), clock.clone())
        .unwrap()
        .with_todo_cap(2)
        .with_scheduler(
            scheduler::Config::new("Europe/Moscow", [(EVENT.into(), Some(flow()))].into()).unwrap(),
        )
        .with_morning_model(model.clone());
    let host = UserHost::open(&storage, Arc::new(NoModel), |_| Ok(())).unwrap();
    host.memory
        .put_source("synthetic:fixture", "Synthetic meetings and tasks")
        .unwrap();
    for (title, start, end) in [
        (
            "Планёрка",
            "2026-12-10T10:00:00+03:00",
            "2026-12-10T10:30:00+03:00",
        ),
        (
            "Бюджет",
            "2026-12-10T15:00:00+03:00",
            "2026-12-10T16:00:00+03:00",
        ),
    ] {
        let entity = host.memory.reserve_entity("synthetic", title).unwrap();
        host.memory
            .apply_trusted_slot(
                "synthetic:fixture",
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
    let mut todos = vec![];
    for i in 0..2 {
        let source = format!("demo:inbox.csv:{i}");
        host.memory
            .put_source(
                &source,
                &serde_json::json!({
                    "from_name": format!("Synthetic sender {i}"),
                    "from_email": format!("sender{i}@example.test"),
                    "subject": format!("Synthetic letter {i}"),
                    "body": "Synthetic body",
                    "received": "2026-12-10 07:00",
                })
                .to_string(),
            )
            .unwrap();
        todos.push(serde_json::json!({
            "source": source, "why": "Ответить можете только вы", "date": "2026-12-10",
            "kind": "reply", "person": null,
        }));
    }
    for title in [
        "Подписать заявку",
        "Подготовить вопросы",
        "Прочитать регламент",
    ] {
        todos.push(serde_json::json!({
            "source": "synthetic:fixture", "why": "Только вы", "date": "2026-12-10",
            "kind": "hands_only", "title": title, "entity": null,
        }));
    }
    host.admit_todos(
        serde_json::from_value(serde_json::Value::Array(todos)).unwrap(),
        chrono_tz::Europe::Moscow,
    )
    .unwrap();
    let create = RunId("create-agent-digest".into());
    host.start(
        create.clone(),
        manual(NodeKey {
            plugin: scheduler::PLUGIN.into(),
            name: "create".into(),
        }),
        Start::Manual(Bindings::from([
            ("event".into(), Value::Text(EVENT.into())),
            ("expression".into(), Value::Text("30 8 * * *".into())),
        ])),
    )
    .await
    .unwrap();
    for _ in 0..20 {
        host.drive_once().await;
        if matches!(
            host.status(&create).await.unwrap(),
            Status::Completed { .. }
        ) {
            break;
        }
    }
    let morning = || {
        host.chat
            .history(None, 20)
            .unwrap()
            .messages
            .into_iter()
            .find(|m| matches!(m.body, ChatBody::Morning { .. }))
    };
    let notices = || {
        host.chat
            .history(None, 20)
            .unwrap()
            .messages
            .into_iter()
            .filter(|m| matches!(&m.body, ChatBody::Service { text } if *text == cynosure_contract::chat::plain(DELAY_NOTICE)))
            .count()
    };
    clock.0.store(
        at("2026-12-10T08:30:00+03:00").timestamp_millis(),
        Ordering::Relaxed,
    );
    for _ in 0..10 {
        host.drive_once().await;
    }
    // The model is down: no summary, one notice, and the step waits.
    assert!(morning().is_none());
    assert_eq!(notices(), 1);
    assert_eq!(model.calls.lock().unwrap().len(), 1);
    // A failed morning no longer holds new decisions back.
    assert!(!host.compose.holds_decisions());
    // After the backoff the step runs again; the checks send the first
    // filling back and the corrected one is published.
    clock.0.fetch_add(31_000, Ordering::Relaxed);
    for _ in 0..10 {
        host.drive_once().await;
        if morning().is_some() {
            break;
        }
    }
    let published = morning().expect("summary after recovery");
    assert_eq!(notices(), 1, "the delay is announced once");
    let calls = model.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 3);
    assert!(calls[2].contains("/tasks/4/id: The id is not among the candidates."));
    assert!(calls[2].contains("/meetings/0/group: The meeting names a group"));
    let seen = model.seen.lock().unwrap()[0].clone();
    assert_eq!(seen.task_limit, 2);
    // The store admitted two of three actions (N = 2); both letters count apart.
    assert_eq!(seen.tasks.len(), 4);
    assert_eq!(seen.meetings.len(), 2);
    let ChatBody::Morning {
        day,
        day_groups,
        summary,
        ..
    } = published.body
    else {
        unreachable!()
    };
    assert_eq!(day_groups.len(), 1);
    assert!(day.iter().all(|entry| matches!(
        entry,
        cynosure_contract::chat::DayEntry::Meeting { group: Some(0), .. }
            | cynosure_contract::chat::DayEntry::Free { .. }
    )));
    let summary = summary.expect("the agent's selection");
    // Both letters and both admitted actions: mail does not count.
    assert_eq!(summary.tasks.len(), 4);
    assert_eq!(summary.task_limit, 2);
    assert_eq!(
        summary
            .notes
            .iter()
            .filter(|n| matches!(n.target, MorningTarget::Task { .. }))
            .count(),
        2
    );
    let usage = host.compose.usage(&host_run(&host).await).unwrap();
    // One research turn, kept across the retry, and three compressions.
    assert_eq!(usage.calls, 4);
    // `/день` reads the same grouping.
    let fresh = latest(&host).await.unwrap().unwrap();
    assert_eq!(fresh.groups.len(), 1);
    assert!(fresh.meetings.iter().all(|m| m.group == Some(0)));
}

async fn host_run(host: &UserHost) -> RunId {
    for run in host.executor.runs().await.unwrap() {
        if host.compose.usage(&run).unwrap().calls > 0 {
            return run;
        }
    }
    panic!("no morning run")
}
