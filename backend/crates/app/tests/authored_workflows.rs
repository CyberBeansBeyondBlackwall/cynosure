use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use cynosure_app::{
    DemoClock, MockUser, NoModel, UserHost, UserStorage,
    authored_workflows::{
        AuthoredWorkflows, WorkflowError, WorkflowSnapshot, WorkflowVersion, WorkflowVersions,
    },
    router,
};
use cynosure_contract::{
    approval::CapabilityApproval,
    chat::{ChatLink, DecisionState, MessageId},
    plugin::{NodeKey, NodeRegistration, PluginRegistration},
    types::{Bindings, Type},
};
use cynosure_flow_executor::{
    Status,
    checker::{Capability, Code, Effect, Registry},
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

const NAME: &str = "synthetic-rule";
const ACTOR: &str = "synthetic-owner";

fn scratch() -> tempfile::TempDir {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../tmp");
    std::fs::create_dir_all(&path).unwrap();
    tempfile::tempdir_in(path).unwrap()
}

#[derive(Default)]
struct Source(Mutex<BTreeMap<String, String>>);
impl Source {
    fn put(&self, ch: &str, document: String) -> WorkflowVersion {
        let commit = ch.repeat(40);
        self.0.lock().unwrap().insert(commit.clone(), document);
        WorkflowVersion {
            name: NAME.into(),
            commit,
        }
    }
}
impl WorkflowVersions for Source {
    fn exact(&self, version: &WorkflowVersion) -> cynosure_app::Result<Option<WorkflowSnapshot>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .get(&version.commit)
            .map(|document| WorkflowSnapshot {
                version: version.clone(),
                document: document.clone(),
            }))
    }
    fn try_summary(&self, version: &WorkflowVersion) -> cynosure_app::Result<Option<String>> {
        Ok((version.commit == "a".repeat(40)).then(|| "isolated 1s timer trial".into()))
    }
}
fn timer(trigger: Value, delay: u64) -> String {
    json!({"trigger":trigger,"entry":"pause","nodes":{"pause":{"kind":"timer","delay":{"amount":delay,"unit":"seconds"}}}, "control_edges":{}, "data_edges":[]}).to_string()
}
fn manual(delay: u64) -> String {
    timer(json!({"kind":"manual"}), delay)
}
fn key() -> NodeKey {
    NodeKey {
        plugin: "fixture".into(),
        name: "protected".into(),
    }
}
fn registration(approval: CapabilityApproval) -> PluginRegistration {
    PluginRegistration {
        plugin: key().plugin,
        events: [("arrival".into(), Type::Text)].into(),
        nodes: vec![NodeRegistration {
            key: key(),
            inputs: Default::default(),
            outputs: Default::default(),
            slot_requirements: vec![],
            approval,
        }],
    }
}
fn fixture(
    path: &Path,
    source: Arc<Source>,
    clock: Arc<DemoClock>,
    protected: Arc<AtomicBool>,
) -> Arc<UserHost> {
    let config = AuthoredWorkflows::new(ACTOR.into(), source, move |_| {
        let effect = if protected.load(Ordering::SeqCst) {
            Effect::MailToLeadership
        } else {
            Effect::Ordinary
        };
        Registry {
            // A trusted review adapter must not override the actual executor descriptor.
            plugins: [("fixture".into(), registration(CapabilityApproval::Required))].into(),
            capabilities: [(
                key(),
                Capability {
                    effect,
                    approval_supported: true,
                    slot_command_supported: false,
                    wait: None,
                },
            )]
            .into(),
            ..Default::default()
        }
    });
    let storage = UserStorage::new(path, clock)
        .unwrap()
        .with_authored_workflows(config);
    UserHost::open(&storage, Arc::new(NoModel), |channels| {
        channels.register(
            registration(CapabilityApproval::NotRequired),
            "fixture-reader",
        )?;
        Ok(())
    })
    .unwrap()
}
struct Web {
    base: String,
    task: tokio::task::JoinHandle<()>,
    client: Client,
}
impl Web {
    async fn open(host: Arc<UserHost>, actor: &str) -> Self {
        let app = router(MockUser::new(actor.into(), host), PathBuf::new());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/api", listener.local_addr().unwrap());
        let task = tokio::spawn(async {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            base,
            task,
            client: Client::builder().no_proxy().build().unwrap(),
        }
    }
    async fn post(&self, path: &str, data: Value) -> StatusCode {
        self.client
            .post(format!("{}{path}", self.base))
            .json(&data)
            .send()
            .await
            .unwrap()
            .status()
    }
    async fn reply(&self, link: ChatLink, answer: &str) -> StatusCode {
        self.post("/chat/decisions", json!({"target":{"message":link.message,"page":link.page,"revision":1},"answer":answer})).await
    }
    async fn rules(&self) -> Value {
        self.client
            .get(format!("{}/workflows/rules", self.base))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }
}
impl Drop for Web {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn exact_approval_survives_draft_edits_restart_and_rule_changes() {
    let dir = scratch();
    let path = dir.path().join("authored.sqlite");
    let source = Arc::new(Source::default());
    let a = source.put("a", manual(1));
    let clock = Arc::new(DemoClock::Fixed(0));
    let protected = Arc::new(AtomicBool::new(true));
    let open = || fixture(&path, source.clone(), clock.clone(), protected.clone());
    let host = open();
    let web = Web::open(host.clone(), ACTOR).await;
    let older_card = host.propose_workflow(a.clone(), None).await.unwrap();
    let b = source.put("b", manual(2));
    let message = host.chat.get(older_card).unwrap().unwrap();
    let card = &message.body.pages()[0].card;
    let display = serde_json::to_string(card).unwrap();
    assert!(display.contains(&a.commit) && display.contains("isolated 1s timer trial"));
    assert!(display.contains("Изменения кода") && display.contains("Ручной запуск"));
    assert_eq!(
        web.post("/chat", json!({"text":"Да","reply_to":older_card}))
            .await,
        StatusCode::CREATED
    );
    assert_eq!(
        host.chat.get(older_card).unwrap().unwrap().body.pages()[0].state,
        DecisionState::Pending
    );
    assert!(
        host.start_authored_manual(NAME, Bindings::new())
            .await
            .unwrap()
            .is_none()
    );
    let other = Web::open(host.clone(), "wrong-actor").await;
    assert_eq!(other.reply(older_card, "yes").await, StatusCode::FORBIDDEN);
    let forged = ChatLink {
        message: MessageId(uuid::Uuid::new_v4()),
        ..older_card
    };
    assert_eq!(web.reply(forged, "yes").await, StatusCode::CONFLICT);
    assert_eq!(web.reply(older_card, "yes").await, StatusCode::NO_CONTENT);
    assert_eq!(web.reply(older_card, "yes").await, StatusCode::CONFLICT);
    let first_run = host
        .start_authored_manual(NAME, Bindings::new())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        host.authored_run_version(&first_run).await.unwrap(),
        Some(a.clone())
    );
    let declined = host.propose_workflow(b.clone(), None).await.unwrap();
    let msg = host.chat.get(declined).unwrap().unwrap();
    let draft = msg.body.pages()[0].card.draft.as_ref().unwrap();
    assert!(draft.text.contains("-{") && draft.text.contains("+{"));
    assert_eq!(web.reply(declined, "no").await, StatusCode::NO_CONTENT);
    assert_eq!(web.rules().await[0]["version"]["commit"], a.commit);
    let approve_b = host.propose_workflow(b.clone(), None).await.unwrap();
    assert_eq!(web.reply(approve_b, "yes").await, StatusCode::NO_CONTENT);
    let run_b = host
        .start_authored_manual(NAME, Bindings::new())
        .await
        .unwrap()
        .unwrap();
    let disable =
        json!({"action":"disable","name":NAME,"revision":web.rules().await[0]["revision"]});
    assert_eq!(
        other.post("/workflows/rules", disable.clone()).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        web.post("/workflows/rules", disable.clone()).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        web.post("/workflows/rules", disable).await,
        StatusCode::CONFLICT
    );
    drop(other);
    drop(web);
    drop(host);
    let host = open();
    let web = Web::open(host.clone(), ACTOR).await;
    assert_eq!(web.reply(older_card, "yes").await, StatusCode::CONFLICT);
    assert!(
        host.start_authored_manual(NAME, Bindings::new())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        host.authored_run_version(&first_run).await.unwrap(),
        Some(a.clone())
    );
    assert_eq!(host.authored_run_version(&run_b).await.unwrap(), Some(b));
    let driver = tokio::spawn({
        let host = host.clone();
        async move { host.drive().await }
    });
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if let (
                Status::AwaitingTimer { deadline_ms: a },
                Status::AwaitingTimer { deadline_ms: b },
            ) = (
                host.status(&first_run).await.unwrap(),
                host.status(&run_b).await.unwrap(),
            ) {
                assert_eq!((a, b), (1000, 2000));
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    driver.abort();
    let revision = web.rules().await[0]["revision"].clone();
    let restore =
        |commit: &str| json!({"action":"restore","name":NAME,"revision":revision,"commit":commit});
    assert_eq!(
        web.post("/workflows/rules", restore(&"c".repeat(40))).await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        web.post("/workflows/rules", restore(&a.commit)).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        web.post("/workflows/rules", restore(&a.commit)).await,
        StatusCode::CONFLICT
    );
    let restored_run = host
        .start_authored_manual(NAME, Bindings::new())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        host.authored_run_version(&restored_run).await.unwrap(),
        Some(a)
    );
}

#[tokio::test]
async fn protected_policy_and_exact_bytes_are_rechecked_at_each_admission() {
    let dir = scratch();
    let source = Arc::new(Source::default());
    let protected = Arc::new(AtomicBool::new(true));
    let host = fixture(
        &dir.path().join("rules.sqlite"),
        source.clone(),
        Arc::new(DemoClock::Fixed(0)),
        protected.clone(),
    );
    let web = Web::open(host.clone(), ACTOR).await;
    let doc = json!({"trigger":{"kind":"manual"},"entry":"act","nodes":{"act":{"kind":"plugin","node":key(),"add_approval":false}},"control_edges":{},"data_edges":[]}).to_string();
    let a = source.put("a", doc);
    let err = host.propose_workflow(a.clone(), None).await.unwrap_err();
    assert!(
        matches!(err.downcast_ref(), Some(WorkflowError::Rejected(d)) if d.code == Code::ApprovalRequired)
    );
    protected.store(false, Ordering::SeqCst);
    let link = host.propose_workflow(a, None).await.unwrap();
    protected.store(true, Ordering::SeqCst);
    assert_eq!(web.reply(link, "yes").await, StatusCode::CONFLICT);
    protected.store(false, Ordering::SeqCst);
    assert_eq!(web.reply(link, "yes").await, StatusCode::NO_CONTENT);
    protected.store(true, Ordering::SeqCst);
    assert!(
        host.start_authored_manual(NAME, Bindings::new())
            .await
            .is_err()
    );
    let b = source.put("b", manual(3));
    let link = host.propose_workflow(b.clone(), None).await.unwrap();
    // Simulate a faulty trusted source returning different bytes for the same ID.
    source.put("b", format!("{}\n", manual(3)));
    assert_eq!(web.reply(link, "yes").await, StatusCode::CONFLICT);
    source.put("b", manual(3));
    assert_eq!(web.reply(link, "yes").await, StatusCode::NO_CONTENT);
    source.put("b", manual(4));
    let err = host
        .start_authored_manual(NAME, Bindings::new())
        .await
        .unwrap_err();
    assert!(matches!(
        err.downcast_ref(),
        Some(WorkflowError::ChangedSnapshot)
    ));
}

#[tokio::test]
async fn schedule_is_reported_not_silently_enabled() {
    let dir = scratch();
    let source = Arc::new(Source::default());
    let a = source.put(
        "a",
        timer(
            json!({"kind":"schedule","expression":"*/5 * * * *", "time_zone":"UTC"}),
            1,
        ),
    );
    let host = fixture(
        &dir.path().join("rules.sqlite"),
        source,
        Arc::new(DemoClock::Fixed(0)),
        Arc::new(AtomicBool::new(true)),
    );
    let err = host.propose_workflow(a, None).await.unwrap_err();
    assert!(
        matches!(
            err.downcast_ref(),
            Some(WorkflowError::UnsupportedTrigger("schedule"))
        ),
        "{err}"
    );
}
