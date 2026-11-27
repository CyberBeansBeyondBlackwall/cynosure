use super::*;
use cynosure_contract::{
    approval::CapabilityApproval,
    plugin::{NodeRegistration, PluginRegistration},
    types::Type,
};
use cynosure_flow_executor::checker::{Capability, Code, Effect, WaitKind};

const COMMIT: &str = "0123456789012345678901234567890123456789";
const PLUGIN_DOC: &str = r#"{
  "trigger":{"kind":"plugin_event","plugin":"mock","event":"trigger"},
  "entry":"try_it",
  "nodes":{"try_it":{"kind":"plugin","node":{"plugin":"mock","name":"process"}}},
  "control_edges":{},"data_edges":[]
}"#;
const THINK_DOC: &str = r#"{
  "trigger":{"kind":"manual"},"entry":"think",
  "nodes":{"think":{"kind":"think","spec":{"task":"classify","inputs":{},"response":{"kind":"text"}}}},
  "control_edges":{},"data_edges":[]
}"#;

fn snapshot(doc: &str) -> Snapshot {
    Snapshot::from_trusted_load("demo".into(), COMMIT.into(), doc.as_bytes().into()).unwrap()
}

fn key() -> NodeKey {
    NodeKey {
        plugin: "mock".into(),
        name: "process".into(),
    }
}
fn registry(effect: Effect, approval: CapabilityApproval, wait: Option<WaitKind>) -> Registry {
    Registry {
        plugins: [(
            "mock".into(),
            PluginRegistration {
                plugin: "mock".into(),
                nodes: vec![NodeRegistration {
                    key: key(),
                    inputs: [("event".into(), Type::Text)].into(),
                    outputs: [("echo".into(), Type::Text)].into(),
                    slot_requirements: vec![],
                    approval,
                }],
                events: [("trigger".into(), Type::Text)].into(),
            },
        )]
        .into(),
        capabilities: [(
            key(),
            Capability {
                effect,
                approval_supported: true,
                slot_command_supported: false,
                wait,
            },
        )]
        .into(),
        ..Default::default()
    }
}

fn event(value: Value) -> Event {
    Event {
        plugin: "mock".into(),
        event: "trigger".into(),
        value,
    }
}
fn case(origin: Origin, value: Value) -> Case {
    Case {
        origin,
        start: TrialStart::Event(event(value)),
        followups: vec![],
    }
}
fn manual() -> Case {
    Case {
        origin: Origin::Synthetic,
        start: TrialStart::Manual(Bindings::new()),
        followups: vec![],
    }
}
fn text(value: &str) -> Value {
    Value::Text(value.into())
}
fn echo(request: &ApprovalRequest) -> Simulated {
    Simulated::Reply([("echo".into(), request.inputs["event"].clone())].into())
}

struct TestHost {
    dir: tempfile::TempDir,
    stubs: HashMap<NodeKey, Simulation>,
}
impl TestHost {
    fn new(reply: Simulation) -> Self {
        let cwd = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tmp");
        std::fs::create_dir_all(&cwd).unwrap();
        Self {
            dir: tempfile::tempdir_in(cwd).unwrap(),
            stubs: [(key(), reply)].into(),
        }
    }
    fn sandbox(&self) -> Sandbox<'_> {
        Sandbox {
            scratch: self.dir.path(),
            simulation_id: "fixture-v1",
            stubs: &self.stubs,
            think: ThinkMode::Disabled,
            limits: Limits::default(),
        }
    }
}

#[tokio::test]
async fn replay_and_synthetic_share_validation_and_preserve_revision() {
    let host = TestHost::new(echo);
    let r = registry(Effect::Ordinary, CapabilityApproval::NotRequired, None);
    let inputs = [Origin::Replay, Origin::Synthetic]
        .into_iter()
        .flat_map(|origin| [case(origin, text("hello")), case(origin, Value::Bool(true))])
        .collect();
    let report = run(snapshot(PLUGIN_DOC), &r, inputs, host.sandbox())
        .await
        .unwrap();
    assert_eq!(report.revision.name(), "demo");
    assert_eq!(report.revision.commit(), COMMIT);
    assert_eq!(
        report.revision.document_sha256(),
        format!("{:x}", Sha256::digest(PLUGIN_DOC.as_bytes()))
    );
    assert_eq!(
        report.summary(),
        Summary {
            started: 2,
            completed: 2,
            rejected: 2,
            proposed_actions: 2,
            ..Summary::default()
        }
    );
    for (i, item) in report.runs.iter().enumerate() {
        assert_eq!(item.index, i);
        assert_eq!(
            item.origin,
            if i < 2 {
                Origin::Replay
            } else {
                Origin::Synthetic
            }
        );
        if i % 2 == 0 {
            assert_eq!(
                item.outcome,
                Outcome::Completed {
                    outputs: [("echo".into(), text("hello"))].into()
                }
            );
        } else {
            assert_eq!(
                item.outcome,
                Outcome::Rejected {
                    reason: InputError::InvalidEvent { followup: None }
                }
            );
        }
    }
    assert_ne!(
        report.runs[0].proposed_actions[0].invocation.run,
        report.runs[2].proposed_actions[0].invocation.run
    );
    assert_eq!(std::fs::read_dir(host.dir.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn protected_gate_is_reported_without_calling_the_stub_and_registry_is_rechecked() {
    let host = TestHost::new(|_| panic!("gated action must not be dispatched"));
    let r = registry(Effect::MailToLeadership, CapabilityApproval::Required, None);
    let doc = snapshot(PLUGIN_DOC);
    assert!(doc.check(&r).is_ok());
    let changed = registry(
        Effect::MailToLeadership,
        CapabilityApproval::NotRequired,
        None,
    );
    assert!(matches!(
        run(snapshot(PLUGIN_DOC), &changed, vec![], host.sandbox()).await,
        Err(AdmissionError::Check(Diagnostic {
            code: Code::ApprovalRequired,
            ..
        }))
    ));
    let report = run(
        doc,
        &r,
        vec![case(Origin::Replay, text("draft"))],
        host.sandbox(),
    )
    .await
    .unwrap();
    let run = &report.runs[0];
    assert_eq!(
        run.outcome,
        Outcome::Waiting {
            reason: Wait::Approval
        }
    );
    assert!(run.proposed_actions.is_empty());
    let [Prompt::Approval(request)] = run.prompts.as_slice() else {
        panic!("expected one approval prompt")
    };
    assert_eq!(request.inputs["event"], text("draft"));
}

#[tokio::test]
async fn prompts_and_invalid_simulated_replies_are_not_actions_or_success() {
    let r = registry(
        Effect::Ordinary,
        CapabilityApproval::NotRequired,
        Some(WaitKind::HumanReply),
    );
    let report = async |stub| {
        let host = TestHost::new(stub);
        run(
            snapshot(PLUGIN_DOC),
            &r,
            vec![case(Origin::Synthetic, text("question"))],
            host.sandbox(),
        )
        .await
        .unwrap()
    };
    let waited = report(|_| Simulated::Wait).await;
    assert_eq!(
        waited.runs[0].outcome,
        Outcome::Waiting {
            reason: Wait::HumanReply
        }
    );
    assert_eq!(waited.summary().human_prompts, 1);
    assert_eq!(waited.summary().proposed_actions, 0);
    assert_eq!(report(echo).await.summary().completed, 1);
    let bad = report(|_| Simulated::Reply(Default::default())).await;
    assert_eq!(
        bad.runs[0].outcome,
        Outcome::Failed {
            reason: Failure::InvalidSimulationOutput { node: key() }
        }
    );
}

#[tokio::test]
async fn scoped_events_are_validated_and_missing_events_remain_waiting() {
    // Trigger output is not needed here: an independent manual start buffers
    // a scoped event for the waiting node. The second case must not see it.
    let doc = r#"{"trigger":{"kind":"manual"},"entry":"wait","nodes":{"wait":{"kind":"wait_for_event","plugin":"mock","event":"trigger"}},"control_edges":{},"data_edges":[]}"#;
    let r = registry(Effect::Ordinary, CapabilityApproval::NotRequired, None);
    let host = TestHost::new(echo);
    let cases = vec![
        Case {
            followups: vec![event(text("ready"))],
            ..manual()
        },
        manual(),
        Case {
            followups: vec![event(Value::Bool(false))],
            ..manual()
        },
    ];
    let trial = run(snapshot(doc), &r, cases, host.sandbox()).await.unwrap();
    assert_eq!(
        trial.runs[0].outcome,
        Outcome::Completed {
            outputs: [("event".into(), text("ready"))].into()
        }
    );
    assert_eq!(
        trial.runs[1].outcome,
        Outcome::Waiting {
            reason: Wait::Event {
                plugin: "mock".into(),
                event: "trigger".into()
            }
        }
    );
    assert_eq!(
        trial.runs[2].outcome,
        Outcome::Rejected {
            reason: InputError::InvalidEvent { followup: Some(0) }
        }
    );
}

#[tokio::test]
async fn resource_caps_cannot_yield_success_or_dispatch_over_budget() {
    let host = TestHost::new(|_| panic!("over-budget command must not be simulated"));
    let r = registry(Effect::Ordinary, CapabilityApproval::NotRequired, None);
    for (limits, reason) in [
        (
            Limits {
                max_steps_per_case: 0,
                ..Limits::default()
            },
            Limit::Steps,
        ),
        (
            Limits {
                max_output_bytes: 1,
                ..Limits::default()
            },
            Limit::Output,
        ),
        (
            Limits {
                max_time: Duration::ZERO,
                ..Limits::default()
            },
            Limit::Time,
        ),
    ] {
        let report = run(
            snapshot(PLUGIN_DOC),
            &r,
            vec![case(Origin::Synthetic, text("hello"))],
            Sandbox {
                limits,
                ..host.sandbox()
            },
        )
        .await
        .unwrap();
        assert_eq!(report.runs[0].outcome, Outcome::Incomplete { reason });
        assert_eq!(report.summary().completed, 0);
    }
    let limits = Limits {
        max_events: 1,
        ..Limits::default()
    };
    let cases = vec![Case {
        followups: vec![event(text("other"))],
        ..case(Origin::Replay, text("hello"))
    }];
    assert!(matches!(
        run(
            snapshot(PLUGIN_DOC),
            &r,
            cases,
            Sandbox {
                limits,
                ..host.sandbox()
            }
        )
        .await,
        Err(AdmissionError::BatchLimit)
    ));
}

#[tokio::test]
async fn disabled_think_fails_closed_and_injected_stub_is_attributed() {
    let host = TestHost::new(echo);
    let r = Registry::default();
    let disabled = run(snapshot(THINK_DOC), &r, vec![manual()], host.sandbox())
        .await
        .unwrap();
    assert_eq!(
        disabled.runs[0].outcome,
        Outcome::Failed {
            reason: Failure::Think
        }
    );
    let think = ThinkMode::Deterministic {
        id: "classify-v1".into(),
        reply: |_| Ok(text("review")),
    };
    let report = run(
        snapshot(THINK_DOC),
        &r,
        vec![manual()],
        Sandbox {
            think,
            ..host.sandbox()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        report.think,
        ThinkSource::DeterministicStub("classify-v1".into())
    );
    assert_eq!(
        report.runs[0].outcome,
        Outcome::Completed {
            outputs: [("result".into(), text("review"))].into()
        }
    );
    assert!(matches!(
        Snapshot::from_trusted_load("demo".into(), "HEAD".into(), Box::default()),
        Err(AdmissionError::InvalidCommit)
    ));
}

#[tokio::test]
async fn trial_deadline_cancels_a_pending_injected_adapter() {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Pending(Arc<AtomicBool>);
    impl ReadOnlyThink for Pending {
        fn think(&self, _: &MemoryReader, _: ThinkRequest) -> ContractFuture<'_, Value> {
            self.0.store(true, Ordering::Relaxed);
            Box::pin(std::future::pending())
        }
    }

    let host = TestHost::new(echo);
    let r = Registry::default();
    let memory = Arc::new(
        cynosure_memory_store::MemoryStore::open(
            host.dir.path().join("authorized.sqlite"),
            r.components.clone(),
            Default::default(),
        )
        .unwrap(),
    );
    let called = Arc::new(AtomicBool::new(false));
    let trial = run(
        snapshot(THINK_DOC),
        &r,
        vec![manual(), manual()],
        Sandbox {
            think: ThinkMode::Authorized {
                id: "pending-test".into(),
                memory: memory.reader(),
                adapter: Arc::new(Pending(called.clone())),
            },
            limits: Limits {
                max_time: Duration::from_millis(500),
                ..Limits::default()
            },
            ..host.sandbox()
        },
    )
    .await
    .unwrap();
    assert!(called.load(Ordering::Relaxed));
    assert_eq!(
        trial.think,
        ThinkSource::AuthorizedReadOnly("pending-test".into())
    );
    assert_eq!(
        trial.summary(),
        Summary {
            started: 1,
            incomplete: 2,
            ..Default::default()
        }
    );
    assert!(trial.runs.iter().all(|run| run.outcome
        == Outcome::Incomplete {
            reason: Limit::Time
        }));
}
