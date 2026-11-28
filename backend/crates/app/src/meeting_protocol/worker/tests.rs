use super::*;
use crate::{
    DemoClock, MockUser, UserStorage,
    meeting_protocol::{self, tests::PACKAGE},
};
use cynosure_contract::{
    ContractFuture,
    approval::ApprovalVerdict,
    channel::RunId,
    chat::{ChatHistory, DecisionKind, DecisionState},
    flow::{Flow, Node, Trigger},
    think::{Think, ThinkRequest},
};
use cynosure_flow_executor::{Start, Status as RunStatus};
use serde_json::{Value as Json, json};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

#[derive(Default)]
struct FakeLauncher {
    joined: AtomicUsize,
    exited: AtomicBool,
    cleaned: AtomicUsize,
}

impl Launcher for FakeLauncher {
    fn launch(&self, id: &str, job: &Path, results: &Path) -> Result<()> {
        self.joined.fetch_add(1, SeqCst);
        let job: Json = serde_json::from_slice(&fs::read(job)?)?;
        assert_eq!(job["meeting_id"], id);
        assert_eq!(job["scheduled_start"], "2026-12-10T12:30:00+03:00");
        assert_eq!(job["expected_end"], "2026-12-10T13:00:00+03:00");
        assert_eq!(job["platform"], "telemost");
        let dir = results.join(id);
        fs::create_dir(&dir)?;
        let mut output: Json = serde_json::from_str(PACKAGE)?;
        output["meeting_id"] = json!(id);
        output["meeting"] = json!({
            "platform": job["platform"],
            "link": job["link"],
            "title": job["title"],
            "start": "2026-12-10T09:30:25Z",
            "end": "2026-12-10T10:04:00Z",
        });
        fs::write(dir.join("meeting.json"), output.to_string())?;
        Ok(())
    }

    fn finished(&self, _id: &str) -> Result<bool> {
        Ok(self.exited.load(SeqCst))
    }

    fn cleanup(&self, _id: &str) -> Result<()> {
        self.cleaned.fetch_add(1, SeqCst);
        Ok(())
    }
}

struct FakeModel;

impl Think for FakeModel {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move {
            let transcript = as_text(&request.inputs["transcript"])?;
            assert!(transcript.contains("[S2] Решили проверить телескоп"));
            assert!(!transcript.contains("telemost.yandex.ru"));
            assert!(!request.inputs.contains_key("event"));
            Ok(meeting_protocol::model::record([
                (
                    "decisions",
                    Value::List(vec![meeting_protocol::model::record([
                        (
                            "statement",
                            Value::Text("Проверить телескоп перед наблюдениями.".into()),
                        ),
                        ("refs", Value::List(vec![Value::Text("S2".into())])),
                    ])]),
                ),
                ("questions", Value::List(vec![])),
                ("tasks", Value::List(vec![])),
            ]))
        })
    }
}

async fn join(
    host: &UserHost,
    run: &str,
    launcher: &FakeLauncher,
    prior_launches: usize,
) -> Result<String> {
    let run = RunId(run.into());
    let flow = Flow {
        trigger: Trigger::Manual,
        entry: "join".into(),
        nodes: [(
            "join".into(),
            Node::Plugin {
                node: registration().key,
                add_approval: false,
                overrides: vec![],
            },
        )]
        .into(),
        control_edges: Default::default(),
        data_edges: vec![],
        titles: Default::default(),
    };
    host.start(
        run.clone(),
        flow,
        Start::Manual(
            [
                ("platform".into(), Value::Text("telemost".into())),
                (
                    "link".into(),
                    Value::Text("https://telemost.yandex.ru/j/1000000000".into()),
                ),
                ("title".into(), Value::Text("План наблюдений".into())),
                ("start".into(), Value::Time("2026-12-10T09:30:00Z".into())),
                ("end".into(), Value::Time("2026-12-10T10:00:00Z".into())),
            ]
            .into(),
        ),
    )
    .await?;
    host.drive_once().await;
    let RunStatus::AwaitingApproval(request) = host.status(&run).await? else {
        panic!("join must wait for approval");
    };
    let card = crate::web::inbox::present_approval(request.clone()).unwrap();
    assert_eq!(card.subject.as_deref(), Some("План наблюдений"));
    assert!(card.text.contains("2026-12-10T09:30:00Z"));
    assert_eq!(launcher.joined.load(SeqCst), prior_launches);
    host.approvals
        .decide(&request, ApprovalVerdict::Approved)
        .await?;
    for _ in 0..20 {
        host.drive_once().await;
        match host.status(&run).await? {
            RunStatus::Completed { outputs } => return Ok(as_text(&outputs["meeting_id"])?.into()),
            RunStatus::Failed { message } => panic!("join failed: {message}"),
            _ => (),
        }
    }
    Err("meeting join did not complete".into())
}

#[tokio::test(flavor = "multi_thread")]
async fn approved_join_recovers_worker_package_and_projects_web_draft() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let storage = UserStorage::new(dir.path().join("meeting.db"), Arc::new(DemoClock::System))?;
    let launcher = Arc::new(FakeLauncher::default());
    let root = dir.path().join("private");
    let open = || {
        meeting_protocol::open_with_worker(
            &storage,
            Arc::new(FakeModel),
            WorkerConfig {
                root: root.clone(),
                zone: chrono_tz::Europe::Moscow,
                launcher: launcher.clone(),
            },
        )
    };
    let host = open()?;
    let id = join(&host, "join-fixture", &launcher, 0).await?;
    assert_eq!(join(&host, "join-replay", &launcher, 1).await?, id);
    assert_eq!(launcher.joined.load(SeqCst), 1);
    assert!(crate::web_ask::pending(&host).await?.is_empty());

    drop(host);
    launcher.exited.store(true, SeqCst);
    let host = open()?;
    for _ in 0..40 {
        host.drive_once().await;
        if !crate::web_ask::pending(&host).await?.is_empty() {
            break;
        }
    }
    crate::chat::sync(&host).await?;
    assert_eq!(launcher.cleaned.load(SeqCst), 1);
    let path = root.join("results").join(id).join("meeting-scheduled.json");
    let normalized: Json = serde_json::from_slice(&fs::read(path)?)?;
    assert_eq!(normalized["meeting"]["start"], "2026-12-10T12:30:00+03:00");
    assert_eq!(normalized["meeting"]["end"], "2026-12-10T13:00:00+03:00");
    assert_eq!(normalized["segments"][1]["start"], 10.9);

    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let url = format!("http://{}/api/chat", listener.local_addr()?);
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            crate::router(MockUser::new("fixture".into(), host), PathBuf::new()),
        )
        .await
    });
    let result = reqwest::get(url)
        .await?
        .error_for_status()?
        .json::<ChatHistory>()
        .await;
    server.abort();
    let history = result?;
    let pages = history
        .messages
        .iter()
        .flat_map(|m| m.body.pages())
        .collect::<Vec<_>>();
    let [page] = pages.as_slice() else {
        panic!("expected one protocol draft, got {}", pages.len())
    };
    assert_eq!(page.kind, DecisionKind::DraftReview);
    assert_eq!(page.state, DecisionState::Pending);
    let draft = page.card.draft.as_ref().unwrap();
    assert!(draft.text.contains("План наблюдений"));
    assert!(draft.text.contains("12:30 +03:00"));
    assert!(draft.text.contains("13:00 +03:00"));
    assert!(
        draft
            .text
            .contains("Проверить телескоп перед наблюдениями.")
    );
    assert!(draft.text.contains("meeting.json#2 (00:00:10)"));
    Ok(())
}
