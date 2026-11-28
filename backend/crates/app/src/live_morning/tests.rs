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
