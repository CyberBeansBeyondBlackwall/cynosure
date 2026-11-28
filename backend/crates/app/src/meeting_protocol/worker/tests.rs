use super::*;
use crate::{
    DemoClock, MockUser, UserStorage,
    meeting_protocol::{self, tests::PACKAGE},
};
use cynosure_contract::{
    ContractFuture,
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
    start: Option<&'static str>,
    end: Option<&'static str>,
}

impl Launcher for FakeLauncher {
    fn launch(&self, id: &str, job: &Path, results: &Path) -> Result<()> {
        self.joined.fetch_add(1, SeqCst);
        let job: Json = serde_json::from_slice(&fs::read(job)?)?;
        assert_eq!(job["meeting_id"], id);
        let start = self.start.unwrap_or("2026-12-10T12:30:00+03:00");
        assert_eq!(job["scheduled_start"], start);
        assert_eq!(
            job["expected_end"],
            self.end.unwrap_or("2026-12-10T13:00:00+03:00")
        );
        assert_eq!(job["platform"], "telemost");
        let dir = results.join(id);
        fs::create_dir(&dir)?;
        let mut output: Json = serde_json::from_str(PACKAGE)?;
        output["meeting_id"] = json!(id);
        let start = chrono::DateTime::parse_from_rfc3339(start)?;
        output["meeting"] = json!({
            "platform": job["platform"],
            "link": job["link"],
            "title": job["title"],
            "start": (start + chrono::Duration::seconds(25)).to_rfc3339(),
            "end": (start + chrono::Duration::minutes(34)).to_rfc3339(),
        });
        fs::write(dir.join("meeting.json"), output.to_string())?;
        Ok(())
    }

    fn poll(&self, _id: &str, _job: &Path, _result: &Path) -> Result<Poll> {
        Ok(if self.exited.load(SeqCst) {
            Poll::Ready
        } else {
            Poll::Pending
        })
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
        title: None,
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
    meeting_protocol::approve_join(host, &request).await?;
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

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_meeting_proposal_starts_once_and_links_its_transcript() -> Result<()> {
    use cynosure_contract::{
        chat::{ChatAnswer, ChatBody, ChatDecision, ChatPageRevision, ChatSend, TextPart},
        clock::Clock,
    };
    use std::sync::atomic::AtomicI64;

    const OWNER: &str = "fixture-owner";
    const WRITE: &str = r#"{"op":"workflow_write","meeting":{"local_start":"2026-12-10T10:00","link":"https://telemost.yandex.ru/j/1000000000","title":"План наблюдений"},"titles":{"join":"Подключаюсь обсудить наблюдения","wait":"Жду конца встречи","store":"Сохраняю расшифровку","gist":"Выделяю суть","notify":"Рассказываю суть в чате"}}"#;

    struct TestClock(AtomicI64);
    impl Clock for TestClock {
        fn now_ms(&self) -> i64 {
            self.0.load(SeqCst)
        }
    }

    struct ReplyScript(
        Mutex<std::collections::VecDeque<(&'static str, &'static str, &'static str)>>,
    );
    impl Think for ReplyScript {
        fn think(&self, req: ThinkRequest) -> ContractFuture<'_, Value> {
            Box::pin(async move {
                let (kind, value, evidence) = self
                    .0
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("unexpected chat turn");
                if req.invocation.run.0.starts_with("chat-authoring/") {
                    assert!(req.spec.task.contains("now_local"));
                    assert_eq!(
                        as_text(&req.inputs["now_local"])?,
                        "2026-12-10T08:30:00+03:00 (Europe/Moscow)"
                    );
                    assert!(as_text(&req.inputs["tool_receipts"])?.contains(evidence));
                } else {
                    assert!(
                        req.spec
                            .task
                            .contains("specific future online meeting once")
                    );
                }
                Ok(meeting_protocol::model::record([
                    ("kind", Value::Text(kind.into())),
                    ("value", Value::Text(value.into())),
                ]))
            })
        }
    }
    struct GistModel;
    impl cynosure_llm_client::ModelStep for GistModel {
        fn step<'a>(
            &'a self,
            _: &'a ThinkRequest,
            _: &'a [cynosure_llm_client::ToolTurn],
            _: cynosure_llm_client::ToolMode,
        ) -> cynosure_llm_client::StepFuture<'a> {
            panic!("the meeting flow does not research mail")
        }
    }
    impl Think for GistModel {
        fn think(&self, req: ThinkRequest) -> ContractFuture<'_, Value> {
            Box::pin(async move {
                let transcript = as_text(&req.inputs["transcript"])?;
                assert!(transcript.contains("Решили проверить телескоп"));
                Ok(Value::Text("Договорились проверить телескоп.".into()))
            })
        }
    }

    let scratch = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../tmp");
    fs::create_dir_all(&scratch)?;
    let dir = tempfile::tempdir_in(scratch.canonicalize()?)?;
    let git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|p| p.join("git"))
        .find(|p| p.is_absolute() && p.is_file())
        .ok_or("trusted Git executable required")?;
    let due = chrono::DateTime::parse_from_rfc3339("2026-12-10T10:00:00+03:00")?.timestamp_millis();
    let opened =
        chrono::DateTime::parse_from_rfc3339("2026-11-28T08:00:00+03:00")?.timestamp_millis();
    let wall = Arc::new(TestClock(AtomicI64::new(opened)));
    let db = dir.path().join("test.sqlite");
    rusqlite::Connection::open(&db)?;
    let start = crate::demo_clock::START_MS;
    let clock = crate::demo_clock::for_copy(&db, wall.clone(), opened, start, true)?;
    let storage = UserStorage::new(db, clock.clone())?
        .with_chat_mail_workflows(OWNER.into(), &git)?
        .with_scheduler(crate::scheduler::Config::new(
            "Europe/Moscow",
            Default::default(),
        )?);
    let launcher = Arc::new(FakeLauncher {
        start: Some("2026-12-10T10:00:00+03:00"),
        end: Some("2026-12-10T11:00:00+03:00"),
        ..Default::default()
    });
    let open = || {
        UserHost::open_ingestion_with_meetings(
            &storage,
            Arc::new(GistModel),
            |_| Ok(Arc::new(GistModel)),
            WorkerConfig {
                root: dir.path().join("private"),
                zone: chrono_tz::Europe::Moscow,
                launcher: launcher.clone(),
            },
        )
    };
    let host = open()?;
    let send = |text: &str| -> Result<_> {
        Ok(host
            .chat
            .send(
                clock.now_ms(),
                ChatSend {
                    scenario_revision: None,
                    text: text.into(),
                    reply_to: None,
                },
            )?
            .unwrap())
    };
    let missing = send("Сегодня в 10:00 будет встреча. Подключись и расскажи суть.")?;
    let model = ReplyScript(Mutex::new(
        [
            ("workflow", "", ""),
            ("tool", WRITE, ""),
            (
                "text",
                "Пришлите ссылку на встречу?",
                "the meeting URL must come from the user",
            ),
        ]
        .into(),
    ));
    assert!(crate::chat::step_replies(&host, &model).await?);
    assert!(!host.chat.authored_turn_published(missing.id)?);

    let ambiguous = send(
        "В десять будет встреча https://telemost.yandex.ru/j/1000000000, подключись и расскажи суть.",
    )?;
    let model = ReplyScript(Mutex::new(
        [
            ("workflow", "", ""),
            ("text", "На какую дату и время назначена встреча?", ""),
        ]
        .into(),
    ));
    assert!(crate::chat::step_replies(&host, &model).await?);
    assert!(!host.chat.authored_turn_published(ambiguous.id)?);

    let request = send(
        "Сегодня в 10:00 будет встреча «План наблюдений» https://telemost.yandex.ru/j/1000000000, подключись и расскажи суть.",
    )?;
    // A queued request uses the date and time when the user sent it.
    wall.0.fetch_add(60_000, SeqCst);
    let model = ReplyScript(Mutex::new(
        [
            ("workflow", "", ""),
            ("tool", WRITE, ""),
            ("tool", r#"{"op":"workflow_try"}"#, "checked"),
            ("tool", r#"{"op":"workflow_propose"}"#, "tried"),
        ]
        .into(),
    ));
    assert!(crate::chat::step_replies(&host, &model).await?);
    assert!(model.0.lock().unwrap().is_empty());
    let proposal = host
        .chat
        .history(None, 20)?
        .messages
        .into_iter()
        .find(|message| {
            message
                .reply_to
                .is_some_and(|link| link.message == request.id)
        })
        .ok_or("missing proposal")?;
    let [page] = proposal.body.pages() else {
        panic!("expected one proposal page");
    };
    let graph = page.card.draft.as_ref().unwrap().scenario.as_ref().unwrap();
    assert!(graph.trigger.contains("10.12.2026"));
    assert!(graph.trigger.contains("10:00"));
    let steps = graph
        .steps
        .iter()
        .filter_map(|step| step.text.as_deref())
        .collect::<Vec<_>>();
    assert_eq!(steps.len(), 5);
    assert!(steps.contains(&"Подключаюсь обсудить наблюдения"));
    assert!(host.workflow_rules(OWNER)?.is_empty());
    host.drive_once().await;
    assert_eq!(launcher.joined.load(SeqCst), 0);

    assert!(
        host.decide_workflow(
            OWNER,
            ChatDecision {
                target: ChatPageRevision {
                    message: proposal.id,
                    page: page.id,
                    revision: page.revision
                },
                answer: ChatAnswer::Yes,
            }
        )
        .await?
    );
    assert!(host.workflow_rules(OWNER)?[0].enabled);
    host.drive_once().await;
    assert_eq!(launcher.joined.load(SeqCst), 0);

    wall.0.store(opened + (due - start), SeqCst);
    let mut meeting_run = None;
    for _ in 0..20 {
        host.drive_once().await;
        for run in host.executor.runs().await? {
            if matches!(host.status(&run).await?, RunStatus::AwaitingEvent { .. }) {
                meeting_run = Some(run);
                break;
            }
        }
        if meeting_run.is_some() {
            break;
        }
    }
    let run = meeting_run.ok_or("meeting never waited for its end")?;
    assert!(!host.workflow_rules(OWNER)?[0].enabled);
    assert_eq!(launcher.joined.load(SeqCst), 1);

    // A well-typed completion for another run never releases this wait.
    let another = MeetingPackage::parse(PACKAGE)?
        .transcript()?
        .stage(&host.memory)?;
    host.meeting_protocol
        .as_ref()
        .unwrap()
        .events
        .publish_event("ended".into(), Some(RunId("other-meeting".into())), another)
        .await?;
    host.drive_once().await;
    assert!(matches!(
        host.status(&run).await?,
        RunStatus::AwaitingEvent { .. }
    ));

    drop(host);
    launcher.exited.store(true, SeqCst);
    wall.0.store(opened + (due + 120_000 - start), SeqCst);
    let host = open()?;
    for _ in 0..30 {
        host.drive_once().await;
        if matches!(host.status(&run).await?, RunStatus::Completed { .. }) {
            break;
        }
    }
    assert!(matches!(
        host.status(&run).await?,
        RunStatus::Completed { .. }
    ));
    wall.0.store(
        opened + (due - start) + chrono::Duration::days(1).num_milliseconds(),
        SeqCst,
    );
    for _ in 0..4 {
        host.drive_once().await;
    }
    assert_eq!(launcher.joined.load(SeqCst), 1);
    assert_eq!(launcher.cleaned.load(SeqCst), 1);
    assert!(!host.workflow_rules(OWNER)?[0].enabled);
    let gists = host
        .chat
        .history(None, 20)?
        .messages
        .into_iter()
        .filter_map(|message| {
            let ChatBody::Assistant { text } = message.body else {
                return None;
            };
            match text.as_slice() {
                [
                    TextPart::Text { text: start },
                    TextPart::Entity { id, label },
                    TextPart::Text { text: end },
                ] if start == "Встреча «"
                    && label == "План наблюдений"
                    && end == "» закончилась. Суть: Договорились проверить телескоп." =>
                {
                    Some(*id)
                }
                _ => None,
            }
        })
        .collect::<Vec<_>>();
    let [entity] = gists.as_slice() else {
        panic!("expected exactly one linked gist");
    };
    let saved = host
        .memory
        .reader()
        .slot_entity(&cynosure_contract::types::EntityId(entity.0.to_string()))?
        .ok_or("meeting entity missing")?;
    let transcript = saved
        .slots
        .get(&cynosure_contract::slot::SlotName::try_from("transcript")?)
        .ok_or("missing transcript slot")?;
    let stored = serde_json::to_string(&transcript.slot.value)?;
    assert!(stored.contains("Решили проверить телескоп"));
    assert!(stored.contains("meeting.json#2"));
    Ok(())
}

#[derive(Default)]
struct FakeWorkerService {
    posts: AtomicUsize,
    polls: AtomicUsize,
    packages: AtomicUsize,
    job: Mutex<Option<Json>>,
}

const REMOTE_ID: &str = "worker-assigned-id";
const TOKEN: &str = "test-worker-token";

fn assert_bearer(headers: &axum::http::HeaderMap) {
    assert_eq!(headers["authorization"], format!("Bearer {TOKEN}"));
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_worker_recovers_submission_and_publishes_one_protocol() -> Result<()> {
    use axum::{
        Json as Body, Router,
        extract::State,
        http::{HeaderMap, StatusCode},
        routing::{get, post},
    };
    use cynosure_contract::{
        channel::{Direction, Payload, StreamKey},
        journal::Journal,
    };

    let service = Arc::new(FakeWorkerService::default());
    let router = Router::new()
        .route(
            "/jobs",
            post(|State(service): State<Arc<FakeWorkerService>>, headers: HeaderMap, Body(job): Body<Json>| async move {
                assert_bearer(&headers);
                assert_eq!(job["scheduled_start"], "2026-12-10T12:30:00+03:00");
                assert_eq!(job["expected_end"], "2026-12-10T13:00:00+03:00");
                let mut saved = service.job.lock().unwrap();
                let status = match saved.as_ref() {
                    Some(original) => {
                        assert_eq!(original, &job);
                        StatusCode::ACCEPTED
                    }
                    None => {
                        *saved = Some(job);
                        // Simulate losing the first response after the worker accepted.
                        StatusCode::SERVICE_UNAVAILABLE
                    }
                };
                service.posts.fetch_add(1, SeqCst);
                (status, Body(json!({"id": REMOTE_ID})))
            }),
        )
        .route(
            &format!("/jobs/{REMOTE_ID}"),
            get(|State(service): State<Arc<FakeWorkerService>>, headers: HeaderMap| async move {
                assert_bearer(&headers);
                let active = service.polls.fetch_add(1, SeqCst) == 0;
                Body(json!({"state": if active { "transcribing" } else { "complete" }, "reason": null}))
            }),
        )
        .route(
            &format!("/jobs/{REMOTE_ID}/package"),
            get(|State(service): State<Arc<FakeWorkerService>>, headers: HeaderMap| async move {
                assert_bearer(&headers);
                service.packages.fetch_add(1, SeqCst);
                let saved = service.job.lock().unwrap();
                let job = saved.as_ref().unwrap();
                let mut package: Json = serde_json::from_str(PACKAGE).unwrap();
                package["meeting_id"] = job["meeting_id"].clone();
                package["meeting"] = json!({
                    "platform": job["platform"], "link": job["link"], "title": job["title"],
                    "start": "2026-12-10T09:30:25Z", "end": "2026-12-10T10:04:00Z",
                });
                Body(package)
            }),
        )
        .with_state(service.clone());
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let base = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(axum::serve(listener, router).into_future());

    let dir = tempfile::tempdir()?;
    let storage = UserStorage::new(dir.path().join("meeting.db"), Arc::new(DemoClock::System))?;
    let root = dir.path().join("worker");
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&root)?;
    let open = || {
        meeting_protocol::open_with_worker(
            &storage,
            Arc::new(FakeModel),
            WorkerConfig::remote(&root, chrono_tz::Europe::Moscow, &base, TOKEN)?,
        )
    };
    let invitation = json!({
        "platform": "telemost", "link": "https://telemost.yandex.ru/j/1000000000",
        "title": "План наблюдений",
        "start": "2026-12-10T09:30:00Z", "end": "2026-12-10T10:00:00Z",
    })
    .to_string();
    let host = open()?;
    let run = request_join(&host, invitation.as_bytes()).await?;
    host.drive_once().await;
    let RunStatus::AwaitingApproval(request) = host.status(&run).await? else {
        panic!("join must wait for approval");
    };
    crate::chat::sync(&host).await?;
    let history = host.chat.history(None, 10)?;
    let draft = history
        .messages
        .iter()
        .flat_map(|entry| entry.body.pages())
        .find_map(|page| page.card.draft.as_ref())
        .expect("approval includes meeting details");
    assert!(draft.text.contains("2026-12-10T09:30:00Z"));
    assert!(draft.text.contains("telemost.yandex.ru"));
    assert_eq!(service.posts.load(SeqCst), 0);
    meeting_protocol::approve_join(&host, &request).await?;
    tokio::time::timeout(Duration::from_secs(10), async {
        while service.posts.load(SeqCst) == 0 {
            host.drive_once().await;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await?;
    drop(host);

    let host = open()?;
    assert_eq!(request_join(&host, invitation.as_bytes()).await?, run);
    tokio::time::timeout(Duration::from_secs(15), async {
        while crate::web_ask::pending(&host).await?.is_empty() {
            host.drive_once().await;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok::<_, crate::Error>(())
    })
    .await??;
    drop(host);

    let host = open()?;
    host.drive_once().await;
    let messages = host
        .journal
        .read_after(
            StreamKey {
                plugin: "meeting".into(),
                direction: Direction::Inbound,
            },
            0,
            16,
        )
        .await?;
    let ended = messages
        .iter()
        .filter(|row| matches!(&row.payload, Payload::Event { event, .. } if event == "ended"))
        .count();
    assert_eq!(ended, 1);
    assert_eq!(crate::web_ask::pending(&host).await?.len(), 1);
    assert_eq!(service.posts.load(SeqCst), 2);
    assert_eq!(service.polls.load(SeqCst), 2);
    assert_eq!(service.packages.load(SeqCst), 1);
    let id = service.job.lock().unwrap().as_ref().unwrap()["meeting_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let package: Json = serde_json::from_slice(&fs::read(
        root.join("results").join(id).join("meeting-scheduled.json"),
    )?)?;
    assert_eq!(package["meeting"]["start"], "2026-12-10T12:30:00+03:00");
    assert_eq!(package["meeting"]["end"], "2026-12-10T13:00:00+03:00");
    assert_eq!(package["segments"][1]["start"], 10.9);
    server.abort();
    Ok(())
}
