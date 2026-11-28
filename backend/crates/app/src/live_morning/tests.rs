use std::{
    io::Write,
    sync::atomic::{AtomicUsize, Ordering},
};

use cynosure_contract::{
    ContractFuture,
    channel::{Direction, StreamKey},
    journal::Journal,
    think::{Effort, Metered, ThinkRequest, ThinkUsage},
    types::Value,
};
use reqwest::StatusCode;
use tokio::sync::Notify;
use zip::{ZipWriter, write::SimpleFileOptions};

use super::*;

fn archive(path: &Path) {
    let mut zip = ZipWriter::new(std::fs::File::create(path).unwrap());
    for (name, data) in [
        ("leader_profile.md", "# Synthetic profile"),
        (
            "org_structure.csv",
            "id,name,position,role_for_leader,reports_to\np1,Test Person,Reviewer,Owner,Lead\n",
        ),
        (
            "tasks.csv",
            "id,task,owner,due,status,source\nt1,Check,Test Person,2026-12-10,open,synthetic\n",
        ),
        (
            "inbox.csv",
            "id,category,received,from_name,expected_action,from_email,sender_role,to,subject,body,reason,extra\nm1,review,2026-12-09 11:12,Test Person,review,tester@example.invalid,Owner,lead@example.invalid,Synthetic subject,Synthetic body,,\n",
        ),
        (
            "calendar.ics",
            "BEGIN:VCALENDAR\nVERSION:2.0\nBEGIN:VEVENT\nUID:test-meeting\nDTSTART:20261210T120000\nDTEND:20261210T123000\nSUMMARY:Synthetic meeting\nEND:VEVENT\nEND:VCALENDAR\n",
        ),
    ] {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(data.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

#[derive(Default)]
struct TriageModel(AtomicUsize);
impl Think for TriageModel {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Box::pin(async move {
            if request.spec.task.starts_with("Resolve") {
                Ok(Value::Record(
                    [("entity_id".into(), Value::Optional(None))].into(),
                ))
            } else {
                Ok(Value::Record(
                    [
                        ("action".into(), Value::Text("reply".into())),
                        (
                            "recipient".into(),
                            Value::Text("tester@example.invalid".into()),
                        ),
                        ("message".into(), Value::Text("Synthetic proposal".into())),
                    ]
                    .into(),
                ))
            }
        })
    }
}

#[derive(Default)]
struct MorningModel {
    called: Notify,
    release: Notify,
    calls: AtomicUsize,
}
impl Think for MorningModel {
    fn think(&self, _: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async { Err("expected metered call".into()) })
    }
    fn think_metered(&self, request: ThinkRequest) -> ContractFuture<'_, Metered> {
        Box::pin(async move {
            if morning_digest::investigate::is_investigation(&request.spec) {
                return Ok(Metered {
                    value: morning_digest::StubModel.think(request).await?,
                    usage: None,
                });
            }
            assert_eq!(request.spec.effort, Some(Effort::Low));
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.called.notify_one();
            self.release.notified().await;
            Ok(Metered {
                value: morning_digest::StubModel.think(request).await?,
                usage: Some(ThinkUsage {
                    input_tokens: 120,
                    output_tokens: 30,
                    reasoning_tokens: Some(10),
                }),
            })
        })
    }
}

async fn serve(router: axum::Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (root, server)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn click_runs_one_checked_morning_and_preserves_pending_decisions() {
    std::fs::create_dir_all("tmp").unwrap();
    let dir = tempfile::tempdir_in("tmp").unwrap();
    let db = dir.path().join("database.sqlite");
    let path = dir.path().join("archive.zip");
    archive(&path);
    assert!(!db.exists());
    let model = Arc::new(MorningModel::default());
    let triage = Arc::new(TriageModel::default());
    let demo = Demo::prepare(&path, &db, model.clone(), None, |_| Ok(triage.clone()))
        .await
        .unwrap();
    let expected = "/api/debug/live-morning";
    let (normal, normal_server) = serve(crate::router(
        MockUser::new("synthetic".into(), demo.host.clone()),
        dir.path().into(),
    ))
    .await;
    let (live, live_server) = serve(demo.router(dir.path().into()).unwrap()).await;
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let route = format!("{live}{expected}");
    let phase = || async { http.get(&route).send().await.unwrap().text().await.unwrap() };
    let click = || {
        http.post(&route)
            .header("x-cynosure-live-morning", "start")
            .send()
    };
    for method in [reqwest::Method::GET, reqwest::Method::POST] {
        assert_eq!(
            http.request(method, format!("{normal}{expected}"))
                .header("x-cynosure-live-morning", "start")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        http.post(&route).send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        http.post(&route)
            .header("origin", "http://example.invalid")
            .header("x-cynosure-live-morning", "start")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(phase().await, "\"idle\"");
    assert!(
        demo.host
            .chat
            .history(None, 10)
            .unwrap()
            .messages
            .is_empty()
    );
    assert!(demo.host.executor.runs().await.unwrap().is_empty());
    assert_eq!(model.calls.load(Ordering::Relaxed), 0);
    assert_eq!(triage.0.load(Ordering::Relaxed), 0);

    let (first, duplicate) = tokio::join!(click(), click());
    for response in [first, duplicate] {
        assert_eq!(response.unwrap().text().await.unwrap(), "\"running\"");
    }
    tokio::time::timeout(Duration::from_secs(5), model.called.notified())
        .await
        .unwrap();
    assert_eq!(phase().await, "\"running\"");
    assert!(
        demo.host
            .chat
            .history(None, 10)
            .unwrap()
            .messages
            .is_empty()
    );
    model.release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match phase().await.as_str() {
                "\"done\"" => break,
                "\"failed\"" => panic!("morning demo stopped"),
                _ => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(click().await.unwrap().text().await.unwrap(), "\"done\"");
    assert_eq!(model.calls.load(Ordering::Relaxed), 1);
    assert_eq!(triage.0.load(Ordering::Relaxed), 2);
    let messages = demo.host.chat.history(None, 10).unwrap().messages;
    let [msg] = messages.as_slice() else {
        panic!("expected one chat message");
    };
    let ChatBody::Morning {
        date,
        pages,
        day_groups,
        summary: Some(_),
        ..
    } = &msg.body
    else {
        panic!("expected a checked morning");
    };
    assert_eq!(date, DATE);
    assert!(!day_groups.is_empty());
    assert_eq!(pages.len(), 1);
    assert_eq!(
        pages[0].state,
        cynosure_contract::chat::DecisionState::Pending
    );
    let effects = demo
        .host
        .journal
        .read_after(
            StreamKey {
                plugin: triage::STUB.into(),
                direction: Direction::Outbound,
            },
            0,
            1,
        )
        .await
        .unwrap();
    assert!(
        effects.is_empty(),
        "pending decision must not dispatch mail"
    );
    let conn = rusqlite::Connection::open(db).unwrap();
    let calls: (u32, String, u32, u32, u32, String) = conn.query_row(
        "SELECT count(*), effort, input_tokens, output_tokens, reasoning_tokens, outcome FROM morning_usage", [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
    ).unwrap();
    assert_eq!(calls, (1, "low".into(), 120, 30, 10, "accepted".into()));
    normal_server.abort();
    live_server.abort();
}

struct ShootModel;

impl cynosure_llm_client::ModelStep for ShootModel {
    fn step<'a>(
        &'a self,
        _: &'a ThinkRequest,
        _: &'a [cynosure_llm_client::ToolTurn],
        _: cynosure_llm_client::ToolMode,
    ) -> cynosure_llm_client::StepFuture<'a> {
        Box::pin(async {
            Ok(cynosure_llm_client::Step::Final(Value::Record(
                [
                    ("summary".into(), Value::Text("Synthetic letter".into())),
                    ("card".into(), Value::Optional(None)),
                    ("links".into(), Value::List(vec![])),
                    (
                        "intent".into(),
                        Value::Record(
                            [
                                ("kind".into(), Value::Text("archive_newsletter".into())),
                                ("message".into(), Value::Text("Synthetic effect".into())),
                                ("reference".into(), Value::Optional(None)),
                            ]
                            .into(),
                        ),
                    ),
                ]
                .into(),
            )))
        })
    }
}

impl Think for ShootModel {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        if request.inputs.contains_key("transcript") {
            Box::pin(async {
                Ok(Value::Record(
                    ["decisions", "tasks", "questions"]
                        .into_iter()
                        .map(|name| (name.into(), Value::List(vec![])))
                        .collect(),
                ))
            })
        } else {
            Box::pin(async move { morning_digest::StubModel.think(request).await })
        }
    }
}

async fn wait_for_demo(mut phase: impl FnMut() -> Phase) {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            match phase() {
                Phase::Done => break,
                Phase::Failed => panic!("demo stopped"),
                _ => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fresh_regular_day_takes_produce_identical_threads() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("archive.zip");
    archive(&path);
    let model = Arc::new(ShootModel);
    let mut snapshots = Vec::new();
    for take in 0..2 {
        let db = dir.path().join(format!("take-{take}.sqlite"));
        triage::replay::run_regular_day(&path, &db, model.clone(), 3).await?;
        let package = include_str!("../../tests/fixtures/meeting.json")
            .replace("2026-12-10T09:30:00Z", "2026-12-09T12:00:00+03:00")
            .replace("2026-12-10T10:00:00Z", "2026-12-09T12:30:00+03:00");
        let meeting = MeetingTake::new(meeting_protocol::MeetingPackage::parse(&package)?)?;
        let demo = checkpoint(&db, model.clone(), None, Some(meeting)).await?;
        assert_eq!(demo.start_meeting(), None);
        assert_eq!(demo.start(), Phase::Running);
        wait_for_demo(|| demo.phase()).await;
        assert_eq!(demo.start_meeting(), Some(Phase::Running));
        wait_for_demo(|| demo.meeting_phase().unwrap()).await;
        assert_eq!(demo.start_meeting(), Some(Phase::Done));
        let thread = serde_json::to_value(demo.host.chat.history(None, 100)?)?;
        assert_eq!(
            thread["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|message| message["body"]["kind"] == "morning")
                .count(),
            1
        );
        let draft = thread["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|msg| msg["body"]["pages"].as_array())
            .flatten()
            .find_map(|page| page["card"]["draft"]["text"].as_str())
            .expect("published meeting draft");
        assert!(draft.contains("Встреча закончилась 09.12.2026 12:30"));
        assert!(draft.contains("Черновик готов 10.12.2026 08:05"));
        snapshots.push(thread);
    }
    assert_eq!(snapshots[0], snapshots[1]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interactive_regular_day_starts_at_half_past_eight_and_publishes_morning() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("archive.zip");
    let db = dir.path().join("regular-day.sqlite");
    archive(&path);
    let model = Arc::new(ShootModel);
    triage::replay::run_regular_day(&path, &db, model.clone(), 3).await?;

    let real_before = DemoClock::System.now_ms();
    let demo = checkpoint(&db, model, None, None).await?;
    let now = demo.host.clock.now_ms();
    assert!(now >= demo_clock::START_MS);
    assert!(now - demo_clock::START_MS <= DemoClock::System.now_ms() - real_before);
    assert_eq!(demo.start(), Phase::Running);
    wait_for_demo(|| demo.phase()).await;
    let morning = demo.host.chat.latest_morning()?.ok_or("missing morning")?;
    assert!(matches!(morning.body, ChatBody::Morning { date, .. } if date == DATE));
    assert!(morning.at_ms.parse::<i64>()? >= now);
    Ok(())
}
