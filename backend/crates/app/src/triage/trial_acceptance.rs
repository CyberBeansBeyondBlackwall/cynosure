//! Offline two-way triage variant: reuse the coarse protected-category policy
//! (money, personnel, commitments, leadership go to review). It omits sender
//! resolution, manager-profile lookup, SlotWrite, and individual send/digest
//! routes. "Automatic" means no manager review in this simulation, not delivery
//! or a judgment that the original built-in flow could auto-send.
use std::{path::PathBuf, time::Duration};

use cynosure_contract::{
    approval::{ApprovalRequest, CapabilityApproval},
    flow::{ControlRoute, Flow, Node, Trigger},
    plugin::{NodeKey, NodeRegistration, PluginRegistration},
    think::{ThinkRequest, ThinkSpec},
    types::{Bindings, Type, Value},
};
use cynosure_flow_executor::checker::{Capability, Effect, Registry, WaitKind};

use crate::{demo_import, mail, workflow_repo::*, workflow_try::*};

const NAME: &str = "offline-triage";
const EFFECTS: &str = "offline-triage-effects";
const THINK: &str = "protected-category-keywords-v1";
const SIMULATION: &str = "simulated-manager-wait-and-local-handling-v1";

fn key(name: &str) -> NodeKey {
    NodeKey {
        plugin: EFFECTS.into(),
        name: name.into(),
    }
}

fn fixture() -> (Flow, Registry) {
    let mut flow = Flow {
        title: None,
        trigger: Trigger::PluginEvent {
            plugin: mail::PLUGIN.into(),
            event: mail::RECEIVED.into(),
        },
        entry: "classify".into(),
        nodes: [
            (
                "classify".into(),
                Node::Think {
                    spec: ThinkSpec {
                        effort: None,
                        task: THINK.into(),
                        inputs: [("event".into(), mail::received_schema())].into(),
                        response: Type::Bool,
                    },
                },
            ),
            ("needs-review".into(), Node::Branch),
        ]
        .into(),
        control_edges: Default::default(),
        data_edges: vec![],
        titles: Default::default(),
    };
    super::flow::control(&mut flow, "classify", "needs-review", ControlRoute::Next);
    super::flow::data(&mut flow, "classify", "result", "needs-review", "condition");
    let mut registry = Registry::default();
    registry
        .plugins
        .insert(mail::PLUGIN.into(), mail::registration());
    let mut nodes = Vec::new();
    for (name, route, wait) in [
        (
            "manager-review",
            ControlRoute::True,
            Some(WaitKind::HumanReply),
        ),
        ("handle-locally", ControlRoute::False, None),
    ] {
        let key = key(name);
        flow.nodes.insert(
            name.into(),
            Node::Plugin {
                node: key.clone(),
                add_approval: false,
                overrides: vec![],
            },
        );
        super::flow::control(&mut flow, "needs-review", name, route);
        nodes.push(NodeRegistration {
            key: key.clone(),
            inputs: Default::default(),
            outputs: Default::default(),
            slot_requirements: vec![],
            approval: CapabilityApproval::NotRequired,
        });
        registry.capabilities.insert(
            key,
            Capability {
                effect: Effect::Ordinary,
                approval_supported: false,
                slot_command_supported: false,
                wait,
            },
        );
    }
    registry.plugins.insert(
        EFFECTS.into(),
        PluginRegistration {
            plugin: EFFECTS.into(),
            nodes,
            events: Default::default(),
        },
    );
    (flow, registry)
}

fn classify(request: ThinkRequest) -> crate::Result<Value> {
    let Value::Record(fields) = &request.inputs["event"] else {
        return Err("expected mail record".into());
    };
    let review = ["subject", "body"].iter().any(|field| {
        let text = super::as_text(&fields[*field]).to_lowercase();
        [
            "budget",
            "finance",
            "invoice",
            "salary",
            "hiring",
            "headcount",
            "contract",
            "commitment",
            "board",
            "executive",
            "leadership",
            "бюджет",
            "финанс",
            "оплат",
            "зарплат",
            "найм",
            "увольн",
            "договор",
            "обязательств",
            "директор",
            "руководств",
        ]
        .iter()
        .any(|word| text.contains(word))
    });
    Ok(Value::Bool(review))
}

fn case(value: Value, origin: Origin) -> Case {
    Case {
        origin,
        start: TrialStart::Event(Event {
            plugin: mail::PLUGIN.into(),
            event: mail::RECEIVED.into(),
            value,
        }),
        followups: vec![],
    }
}

async fn trial(cases: Vec<Case>) -> TrialReport {
    let scratch = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../tmp");
    std::fs::create_dir_all(&scratch).unwrap();
    let temp = tempfile::tempdir_in(scratch.canonicalize().unwrap()).unwrap();
    let git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|p| p.join("git"))
        .find(|p| p.is_absolute() && p.is_file())
        .expect("Git required");
    let repo = WorkflowRepo::open(&temp.path().join("workflow-repo"), &git).unwrap();
    let (flow, registry) = fixture();
    let name = NAME.parse().unwrap();
    let WriteOutcome::Checked { commit, .. } = repo
        .write(
            WriteRequest {
                name,
                new_string: serde_json::to_string(&flow).unwrap(),
                old_string: None,
            },
            &ChatChange::from_trusted_chat("trial:1", "Offline triage fixture").unwrap(),
            &registry,
        )
        .unwrap()
    else {
        panic!("triage fixture failed admission")
    };
    let document = repo.load_document(&NAME.parse().unwrap(), &commit).unwrap();
    let snapshot = Snapshot::from_trusted_load(
        NAME.into(),
        commit.to_string(),
        document.into_bytes().into_boxed_slice(),
    )
    .unwrap();
    let stubs = [
        (
            key("manager-review"),
            (|_: &ApprovalRequest| Simulated::Wait) as Simulation,
        ),
        (
            key("handle-locally"),
            (|_: &ApprovalRequest| Simulated::Reply(Bindings::new())) as Simulation,
        ),
    ]
    .into();
    run(
        snapshot,
        &registry,
        cases,
        Sandbox {
            scratch: temp.path(),
            simulation_id: SIMULATION,
            stubs: &stubs,
            think: ThinkMode::Deterministic {
                id: THINK.into(),
                reply: classify,
            },
            limits: Limits {
                max_time: Duration::from_secs(60),
                ..Limits::default()
            },
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn triage_trial_validates_inputs_and_simulates_both_routes() {
    let mail = |subject: &str| {
        let Type::Record(schema) = mail::received_schema() else {
            unreachable!()
        };
        Value::Record(
            schema
                .into_iter()
                .map(|(field, ty)| {
                    let value = if ty == Type::Time {
                        Value::Time("2026-01-01T00:00:00Z".into())
                    } else {
                        Value::Text(
                            if field == "subject" {
                                subject
                            } else {
                                "fixture"
                            }
                            .into(),
                        )
                    };
                    (field, value)
                })
                .collect(),
        )
    };
    let report = trial(vec![
        case(mail("Budget decision"), Origin::Synthetic),
        case(mail("Routine update"), Origin::Synthetic),
        case(Value::Text("malformed event".into()), Origin::Synthetic),
    ])
    .await;
    assert_eq!(
        report.runs[0].outcome,
        Outcome::Waiting {
            reason: Wait::HumanReply
        }
    );
    assert!(matches!(report.runs[1].outcome, Outcome::Completed { .. }));
    assert_eq!(
        report.runs[2].outcome,
        Outcome::Rejected {
            reason: InputError::InvalidEvent { followup: None }
        }
    );
    assert_eq!(
        report.summary(),
        Summary {
            started: 2,
            completed: 1,
            waiting: 1,
            rejected: 1,
            proposed_actions: 1,
            human_prompts: 1,
            ..Summary::default()
        }
    );
}

#[tokio::test]
#[ignore = "requires an explicitly supplied private CYNOSURE_TRIAL_ARCHIVE ZIP"]
async fn trial_private_archive_mail() {
    let archive = PathBuf::from(
        std::env::var_os("CYNOSURE_TRIAL_ARCHIVE").expect("private archive path required"),
    );
    let values = demo_import::trial_mail(&archive).expect("private archive parsing failed");
    assert_eq!(values.len(), 80);
    let report = trial(
        values
            .into_iter()
            .map(|value| case(value, Origin::Replay))
            .collect(),
    )
    .await;
    let summary = report.summary();
    assert_eq!(summary.started, 80);
    assert_eq!(summary.completed + summary.waiting, 80);
    assert_eq!(summary.proposed_actions, summary.completed);
    assert_eq!(summary.human_prompts, summary.waiting);
    assert_eq!(summary.approval_prompts, 0);
    assert!(report.runs.iter().all(|run| matches!(
        run.outcome,
        Outcome::Completed { .. }
            | Outcome::Waiting {
                reason: Wait::HumanReply
            }
    )));
    println!(
        "workflow_try: think={:?}; simulation={}; aggregate={}",
        report.think,
        report.simulation,
        serde_json::to_string(&summary).unwrap()
    );
}
