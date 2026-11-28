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
    tempfile::tempdir_in(path.canonicalize().unwrap()).unwrap()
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
    assert!(display.contains(&a.commit));
    assert!(display.contains("Изменения кода"));
    assert_eq!(
        card.draft
            .as_ref()
            .unwrap()
            .scenario
            .as_ref()
            .unwrap()
            .trigger,
        "По запросу"
    );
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

async fn timer_trial(
    host: &UserHost,
    version: &WorkflowVersion,
    scratch: &Path,
) -> cynosure_app::authored_workflows::WorkflowTrial {
    use cynosure_app::workflow_try::{Case, Origin, Sandbox, ThinkMode, TrialStart};
    host.try_workflow(
        version,
        vec![Case {
            origin: Origin::Synthetic,
            start: TrialStart::Manual(Bindings::new()),
            followups: vec![],
        }],
        Sandbox {
            scratch,
            simulation_id: "synthetic-timers",
            stubs: &Default::default(),
            think: ThinkMode::Disabled,
            limits: Default::default(),
        },
    )
    .await
    .unwrap()
}

async fn reject_trial(
    host: &UserHost,
    version: WorkflowVersion,
    trial: &cynosure_app::authored_workflows::WorkflowTrial,
) {
    let err = host
        .propose_workflow_with_trial(version, None, Some(trial))
        .await
        .unwrap_err();
    assert!(matches!(
        err.downcast_ref(),
        Some(WorkflowError::MismatchedTrial)
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn committed_workflow_is_inert_and_trial_attaches_only_to_its_exact_commit_and_name() {
    use cynosure_app::workflow_repo::{
        ChatChange, GitCommand, GitOutcome, WriteOutcome, WriteRequest,
    };

    let dir = scratch();
    let git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|p| p.join("git"))
        .find(|p| p.is_absolute() && p.is_file())
        .expect("git installed");
    let storage = UserStorage::new(
        dir.path().join("user.sqlite"),
        Arc::new(DemoClock::Fixed(0)),
    )
    .unwrap()
    .with_workflow_repo(ACTOR.into(), &git, Default::default())
    .unwrap();
    let host = UserHost::open(&storage, Arc::new(NoModel), |_| Ok(())).unwrap();
    let web = Web::open(host.clone(), ACTOR).await;
    let change = ChatChange::from_trusted_chat("synthetic:1", "Check timer version").unwrap();
    let write = |name: &str, doc: String| {
        host.write_workflow(
            WriteRequest {
                name: name.parse().unwrap(),
                new_string: doc,
                old_string: None,
            },
            &change,
        )
        .unwrap()
    };
    let save = |name: &str, doc: String| {
        let WriteOutcome::Checked {
            commit,
            created: true,
            ..
        } = write(name, doc)
        else {
            panic!("expected a new checked commit");
        };
        WorkflowVersion {
            name: name.into(),
            commit: commit.to_string(),
        }
    };
    let doc = format!("{}  \n", manual(1));
    let a = save(NAME, doc.clone());
    assert!(
        matches!(host.workflow_history(GitCommand::Log { name: NAME.parse().unwrap() }, None).unwrap(), GitOutcome::Output { output } if output.text.contains(&a.commit))
    );
    assert_eq!(web.rules().await, json!([]));
    assert!(
        host.start_authored_manual(NAME, Bindings::new())
            .await
            .unwrap()
            .is_none()
    );

    let other = save("other-rule", doc.clone());
    let same_tree = WorkflowVersion {
        name: NAME.into(),
        commit: other.commit.clone(),
    };
    let trial = timer_trial(&host, &same_tree, dir.path()).await;
    use sha2::{Digest, Sha256};
    assert_eq!(
        trial.report().revision.document_sha256(),
        format!("{:x}", Sha256::digest(doc.as_bytes()))
    );
    assert_eq!(trial.report().summary().started, 1);
    reject_trial(&host, a, &trial).await; // same name and bytes, different commit
    reject_trial(&host, other, &trial).await; // same commit and bytes, different name

    let newer = save(NAME, manual(2));
    assert!(matches!(
        write(NAME, "not json".into()),
        WriteOutcome::Invalid { .. }
    ));
    let card = host
        .propose_workflow_with_trial(same_tree.clone(), None, Some(&trial))
        .await
        .unwrap();
    let message = host.chat.get(card).unwrap().unwrap();
    let card_view = &message.body.pages()[0].card;
    assert!(card_view.extra.is_none());
    let view = serde_json::to_string(card_view).unwrap();
    assert!(view.contains(&same_tree.commit));
    assert!(!view.contains(&newer.commit));
    assert!(
        host.start_authored_manual(NAME, Bindings::new())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(web.reply(card, "yes").await, StatusCode::NO_CONTENT);
    let run = host
        .start_authored_manual(NAME, Bindings::new())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        host.authored_run_version(&run).await.unwrap(),
        Some(same_tree)
    );
}

#[tokio::test]
async fn trial_rejects_different_document_bytes_even_when_version_labels_match() {
    let dir = scratch();
    let source = Arc::new(Source::default());
    let version = source.put("a", manual(1));
    let host = fixture(
        &dir.path().join("user.sqlite"),
        source.clone(),
        Arc::new(DemoClock::Fixed(0)),
        Arc::new(AtomicBool::new(false)),
    );
    let trial = timer_trial(&host, &version, dir.path()).await;
    source.put("a", format!("{}\n", manual(1)));
    reject_trial(&host, version, &trial).await;
}
