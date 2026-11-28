mod support;

use std::collections::BTreeMap;

use cynosure_contract::{
    approval::{ApprovalVerdict, CapabilityApproval},
    channel::{Direction, NodeOutcome, Payload, RunId, StreamKey},
    flow::{ControlEdge, ControlRoute, Flow, Node, Trigger},
    journal::{CursorKey, Journal},
    plugin::PluginRegistration,
    slot::{Slot, SlotRequirement},
    think::ThinkSpec,
    types::{Bindings, DurationValue, EntityId, Ports, Type, Value},
};
use cynosure_flow_executor::{ApprovalOutcome, Error, Executor, SlotLookupError, Start, Status};
use support::*;

fn minutes_plugins() -> Vec<PluginRegistration> {
    vec![
        PluginRegistration {
            plugin: "demo-notes".into(),
            nodes: vec![],
            events: BTreeMap::from([("transcript_ready".into(), Type::Text)]),
        },
        plugin(
            "demo-review",
            "review_minutes",
            Ports::from([("draft".into(), Type::Text)]),
            Ports::from([
                ("draft".into(), Type::Text),
                ("ready".into(), Type::Bool),
                ("feedback".into(), Type::Text),
            ]),
            CapabilityApproval::NotRequired,
        ),
        plugin(
            "demo-mail",
            "distribute_minutes",
            Ports::from([("minutes".into(), Type::Text)]),
            Ports::new(),
            CapabilityApproval::NotRequired,
        ),
    ]
}

fn minutes_flow() -> Flow {
    serde_json::from_str(include_str!(
        "../../contract/tests/fixtures/minutes_approval.json"
    ))
    .unwrap()
}

fn poll(exec: &Executor, id: &RunId) -> Status {
    run(exec.poll(id, 0)).unwrap().status
}

fn ready_at(node: &str) -> Status {
    Status::Ready { node: node.into() }
}

fn review(draft: &str, accepted: bool, feedback: &str) -> Bindings {
    Bindings::from([
        ("draft".into(), text(draft)),
        ("ready".into(), Value::Bool(accepted)),
        ("feedback".into(), text(feedback)),
    ])
}

#[test]
fn minutes_revise_then_review_again_before_distribution() {
    let h = Harness::default();
    h.model
        .responses
        .lock()
        .unwrap()
        .extend([text("Blue folder"), text("Unanimously chose blue folder")]);
    let (exec, _) = h.wire(minutes_plugins());
    let id = RunId("minutes".into());
    h.journal.inbound(
        "demo-notes",
        Payload::Event {
            event: "transcript_ready".into(),
            run: None,
            value: text("Synthetic transcript"),
        },
    );
    let start = || Start::PluginEvent {
        reader: "minutes-trigger".into(),
    };
    assert_eq!(
        run(exec.start(id.clone(), minutes_flow(), start())).unwrap(),
        ready_at("extract")
    );
    assert_eq!(h.journal.last().cursors[0].through, 1);
    assert!(run(exec.start(RunId("other".into()), minutes_flow(), start())).is_err());
    assert_eq!(poll(&exec, &id), ready_at("review"));
    let first = waiting_reply(poll(&exec, &id));
    assert_eq!(first.inputs["draft"], text("Blue folder"));
    assert_eq!(h.journal.outbound("demo-review").len(), 1);
    assert_eq!(h.journal.last().outbox[0].invocation, first.invocation);
    drop(exec);

    let (exec, approvals) = h.wire(minutes_plugins());
    assert_eq!(run(exec.runs()).unwrap(), std::slice::from_ref(&id));
    assert_eq!(waiting_reply(poll(&exec, &id)), first);
    assert_eq!(h.journal.outbound("demo-review").len(), 1);
    h.journal.reply(
        "demo-review",
        &first,
        review("Blue folder", false, "Say whether unanimous"),
    );
    h.journal.conflict();
    assert!(matches!(run(exec.poll(&id, 0)), Err(Error::Conflict)));
    assert_eq!(waiting_reply(run(exec.status(&id)).unwrap()), first);
    assert_eq!(poll(&exec, &id), ready_at("route_review"));
    let applied = h.journal.last();
    assert_eq!(applied.cursors[0].expected, 0);
    assert_eq!(applied.cursors[0].through, 1);
    assert_eq!(poll(&exec, &id), ready_at("revise"));
    assert_eq!(poll(&exec, &id), ready_at("review"));
    let second = waiting_reply(poll(&exec, &id));
    assert_ne!(first.invocation, second.invocation);
    assert_eq!(
        second.inputs["draft"],
        text("Unanimously chose blue folder")
    );
    h.journal
        .reply("demo-review", &first, review("Old", true, ""));
    h.journal
        .reply("demo-other", &second, review("Wrong plugin", true, ""));
    h.journal.reply(
        "demo-review",
        &second,
        review("Unanimously chose blue folder", true, ""),
    );
    assert_eq!(waiting_reply(poll(&exec, &id)), second);
    assert_eq!(h.journal.last().cursors[0].through, 2);
    assert_eq!(poll(&exec, &id), ready_at("route_review"));
    assert_eq!(poll(&exec, &id), ready_at("distribute"));
    let action = pending(poll(&exec, &id));
    assert!(h.journal.outbound("demo-mail").is_empty());
    assert_eq!(action.inputs["minutes"], second.inputs["draft"]);
    assert_eq!(
        run(approvals.decide(&action, ApprovalVerdict::Approved)).unwrap(),
        ApprovalOutcome::Applied
    );
    assert_eq!(
        h.journal.outbound("demo-mail"),
        [Payload::Command {
            invocation: action.invocation.clone(),
            node: action.node.name.clone(),
            inputs: action.inputs.clone()
        }]
    );
    h.journal.reply("demo-mail", &action, Bindings::new());
    assert_eq!(
        poll(&exec, &id),
        Status::Completed {
            outputs: Bindings::new()
        }
    );
    let calls = h.model.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].inputs["event"], text("Synthetic transcript"));
    assert_eq!(calls[1].inputs["feedback"], text("Say whether unanimous"));
}

#[test]
fn batched_reply_poll_commits_only_the_ordered_prefix() {
    let h = Harness::default();
    h.model.responses.lock().unwrap().push_back(text("Draft"));
    let (exec, _) = h.wire(minutes_plugins());
    let id = RunId("minutes".into());
    h.journal.inbound(
        "demo-notes",
        Payload::Event {
            event: "transcript_ready".into(),
            run: None,
            value: text("Synthetic transcript"),
        },
    );
    run(exec.start(
        id.clone(),
        minutes_flow(),
        Start::PluginEvent {
            reader: "minutes-trigger".into(),
        },
    ))
    .unwrap();
    assert_eq!(poll(&exec, &id), ready_at("review"));
    let request = waiting_reply(poll(&exec, &id));
    let append_unrelated = || {
        let mut other = request.clone();
        other.invocation.run = RunId("unrelated".into());
        h.journal.reply("demo-review", &other, Bindings::new());
    };
    for _ in 0..33 {
        append_unrelated();
    }
    h.journal
        .reply("demo-review", &request, review("First match", true, ""));
    h.journal
        .reply("demo-review", &request, review("Duplicate", false, ""));
    let key = CursorKey {
        reader: format!("flow-executor/reply/{}", id.0),
        stream: StreamKey {
            plugin: "demo-review".into(),
            direction: Direction::Inbound,
        },
    };
    let cursor = || run(h.journal.cursor(key.clone())).unwrap();
    let batch = || run(exec.poll_with_reply_batch(&id, 0));

    assert_eq!(waiting_reply(poll(&exec, &id)), request);
    assert_eq!(cursor(), 1);
    let step = batch().unwrap();
    assert!(step.progressed);
    assert_eq!(waiting_reply(step.status), request);
    assert_eq!(cursor(), 33);

    h.journal.conflict();
    assert!(matches!(batch(), Err(Error::Conflict)));
    assert_eq!(cursor(), 33);
    assert_eq!(waiting_reply(run(exec.status(&id)).unwrap()), request);
    assert_eq!(batch().unwrap().status, ready_at("route_review"));
    assert_eq!(cursor(), 34);
    assert_eq!(poll(&exec, &id), ready_at("distribute"));
}

fn required_send() -> (Flow, Vec<PluginRegistration>) {
    let mail = plugin(
        "mail",
        "send",
        Ports::from([("recipient".into(), Type::EntityRef)]),
        Ports::new(),
        CapabilityApproval::Required,
    );
    let flow = Flow {
        title: None,
        trigger: Trigger::Manual,
        entry: "send".into(),
        nodes: BTreeMap::from([(
            "send".into(),
            Node::Plugin {
                node: mail.nodes[0].key.clone(),
                add_approval: false,
                overrides: vec![],
            },
        )]),
        control_edges: BTreeMap::new(),
        data_edges: vec![],
        titles: Default::default(),
    };
    (flow, vec![mail])
}

fn recipient(id: &str) -> Value {
    Value::EntityRef(EntityId(id.into()))
}

#[test]
fn policy_approval_binds_exact_action_across_restart_and_conflict() {
    let h = Harness::default();
    let (flow, plugins) = required_send();
    let (exec, approvals) = h.wire(plugins.clone());
    let id = RunId("required".into());
    let inputs = Bindings::from([("recipient".into(), recipient("committee"))]);
    run(exec.start(id.clone(), flow, Start::Manual(inputs))).unwrap();
    let action = pending(poll(&exec, &id));
    assert_eq!(
        action.inputs["recipient"],
        recipient("fixed:committee@example.invalid")
    );
    assert!(h.journal.outbound("mail").is_empty());
    drop((exec, approvals));
    *h.domain.recipient.lock().unwrap() = Some(EntityId("fixed:new@example.invalid".into()));
    let (exec, approvals) = h.wire(plugins);
    assert_eq!(pending(run(exec.status(&id)).unwrap()), action);
    let mut altered = action.clone();
    altered
        .inputs
        .insert("recipient".into(), recipient("fixed:new@example.invalid"));
    assert_eq!(
        run(approvals.decide(&altered, ApprovalVerdict::Approved)).unwrap(),
        ApprovalOutcome::Ignored
    );
    let mut stale = action.clone();
    stale.invocation.invocation.0 = "0".into();
    assert_eq!(
        run(approvals.decide(&stale, ApprovalVerdict::Approved)).unwrap(),
        ApprovalOutcome::Ignored
    );
    h.journal.reply("mail", &action, Bindings::new());
    assert_eq!(pending(poll(&exec, &id)), action);
    h.journal.conflict();
    assert!(matches!(
        run(approvals.decide(&action, ApprovalVerdict::Approved)),
        Err(Error::Conflict)
    ));
    assert_eq!(pending(run(exec.status(&id)).unwrap()), action);
    assert!(h.journal.outbound("mail").is_empty());
    assert_eq!(
        run(approvals.decide(&action, ApprovalVerdict::Approved)).unwrap(),
        ApprovalOutcome::Applied
    );
    let commit = h.journal.last();
    assert_eq!(commit.outbox[0].inputs, action.inputs);
    assert_eq!(commit.state["decisions"][0]["verdict"], "approved");
    assert_eq!(waiting_reply(run(exec.status(&id)).unwrap()), action);
    assert_eq!(
        run(approvals.decide(&action, ApprovalVerdict::Approved)).unwrap(),
        ApprovalOutcome::Ignored
    );
    assert_eq!(h.journal.outbound("mail").len(), 1);
}

#[test]
fn denial_never_releases_command_even_if_later_approved() {
    let h = Harness::default();
    let (flow, plugins) = required_send();
    let (exec, approvals) = h.wire(plugins);
    let id = RunId("denied".into());
    run(exec.start(
        id.clone(),
        flow,
        Start::Manual(Bindings::from([(
            "recipient".into(),
            recipient("committee"),
        )])),
    ))
    .unwrap();
    let action = pending(poll(&exec, &id));
    assert_eq!(
        run(approvals.decide(&action, ApprovalVerdict::Denied)).unwrap(),
        ApprovalOutcome::Applied
    );
    assert_eq!(h.journal.last().state["decisions"][0]["verdict"], "denied");
    assert_eq!(poll(&exec, &id), Status::Denied);
    assert_eq!(
        run(approvals.decide(&action, ApprovalVerdict::Approved)).unwrap(),
        ApprovalOutcome::Ignored
    );
    assert!(h.journal.outbound("mail").is_empty());
}

#[test]
fn timer_and_event_survive_restart_and_keep_independent_cursors() {
    let h = Harness::default();
    let plugins = minutes_plugins();
    let (exec, _) = h.wire(plugins.clone());
    let id = RunId("reminder".into());
    let flow = Flow {
        title: None,
        trigger: Trigger::Schedule {
            expression: "host-owned".into(),
            time_zone: "UTC".into(),
        },
        entry: "timer".into(),
        nodes: BTreeMap::from([
            (
                "timer".into(),
                Node::Timer {
                    delay: DurationValue {
                        amount: 100.into(),
                        unit: "milliseconds".into(),
                    },
                },
            ),
            (
                "wait".into(),
                Node::WaitForEvent {
                    plugin: "demo-notes".into(),
                    event: "transcript_ready".into(),
                },
            ),
        ]),
        control_edges: BTreeMap::from([(
            "next".into(),
            ControlEdge {
                from: "timer".into(),
                to: "wait".into(),
                route: ControlRoute::Next,
            },
        )]),
        data_edges: vec![],
        titles: Default::default(),
    };
    run(exec.start(id.clone(), flow, Start::Schedule)).unwrap();
    assert_eq!(
        run(exec.poll(&id, 10)).unwrap().status,
        Status::AwaitingTimer { deadline_ms: 110 }
    );
    drop(exec);
    let (exec, _) = h.wire(plugins);
    assert!(!run(exec.poll(&id, 109)).unwrap().progressed);
    assert_eq!(run(exec.poll(&id, 110)).unwrap().status, ready_at("wait"));
    assert!(matches!(poll(&exec, &id), Status::AwaitingEvent { .. }));
    for scope in [None, Some(RunId("elsewhere".into())), Some(id.clone())] {
        h.journal.inbound(
            "demo-notes",
            Payload::Event {
                event: "transcript_ready".into(),
                run: scope,
                value: text("Reminder acknowledged"),
            },
        );
    }
    assert!(matches!(poll(&exec, &id), Status::AwaitingEvent { .. }));
    assert!(matches!(poll(&exec, &id), Status::AwaitingEvent { .. }));
    assert_eq!(
        poll(&exec, &id),
        Status::Completed {
            outputs: Bindings::from([("event".into(), text("Reminder acknowledged"))])
        }
    );
    assert_eq!(h.journal.last().cursors[0].through, 3);
    assert_eq!(
        run(h.journal.cursor(CursorKey {
            reader: "other-reader".into(),
            stream: StreamKey {
                plugin: "demo-notes".into(),
                direction: Direction::Inbound
            }
        }))
        .unwrap(),
        0
    );
}

#[test]
fn validation_precedes_effects_and_wrong_think_output_does_not_advance() {
    let h = Harness::default();
    let (exec, _) = h.wire(minutes_plugins());
    let mut flow = minutes_flow();
    // The revise result matches the port type but is unavailable on first review.
    flow.data_edges[0].from.node = "revise".into();
    let id = RunId("invalid".into());
    assert!(
        matches!(run(exec.start(id.clone(), flow, Start::PluginEvent { reader: "trigger".into() })), Err(Error::Validation(reason)) if reason.contains("may not have completed"))
    );
    let mut flow = Flow {
        title: None,
        trigger: Trigger::Manual,
        entry: "think".into(),
        nodes: BTreeMap::from([(
            "think".into(),
            Node::Think {
                spec: ThinkSpec {
                    effort: None,
                    task: "Sample task".into(),
                    inputs: Ports::from([("prompt".into(), Type::Text)]),
                    response: Type::Text,
                },
            },
        )]),
        control_edges: BTreeMap::new(),
        data_edges: vec![],
        titles: Default::default(),
    };
    assert!(
        run(exec.start(
            id.clone(),
            flow.clone(),
            Start::Manual(Bindings::from([("prompt".into(), Value::Bool(false))]))
        ))
        .is_err()
    );
    let node = flow.nodes.pop_first().unwrap().1;
    flow.entry = "forbidden".into();
    flow.nodes.insert(flow.entry.clone(), node.clone());
    let input = || Start::Manual(Bindings::from([("prompt".into(), text("Example"))]));
    assert!(
        matches!(run(exec.start(id.clone(), flow.clone(), input())), Err(Error::Validation(reason)) if reason.contains("composition"))
    );
    assert!(h.model.calls.lock().unwrap().is_empty());
    assert!(run(exec.runs()).unwrap().is_empty());
    flow.nodes.clear();
    flow.entry = "think".into();
    flow.nodes.insert(flow.entry.clone(), node);
    h.model
        .responses
        .lock()
        .unwrap()
        .extend([Value::Bool(true), text("Retried")]);
    run(exec.start(id.clone(), flow, input())).unwrap();
    assert!(matches!(run(exec.poll(&id, 0)), Err(Error::Validation(_))));
    assert_eq!(run(exec.status(&id)).unwrap(), ready_at("think"));
    assert_eq!(
        poll(&exec, &id),
        Status::Completed {
            outputs: Bindings::from([("result".into(), text("Retried"))])
        }
    );
    let calls = h.model.calls.lock().unwrap();
    assert_eq!(calls[0].invocation, calls[1].invocation);
}

#[test]
fn unavailable_slot_and_changed_registration_fail_closed() {
    let h = Harness::default();
    let (flow, mut plugins) = required_send();
    plugins[0].nodes[0].slot_requirements.push(SlotRequirement {
        input: "recipient".into(),
        type_id: "Text".into(),
    });
    *h.domain.allow_slot_dispatch.lock().unwrap() = true;
    let id = RunId("catalog-change".into());
    let (exec, _) = h.wire(plugins.clone());
    let start = || {
        exec.start(
            id.clone(),
            flow.clone(),
            Start::Manual(Bindings::from([(
                "recipient".into(),
                recipient("committee"),
            )])),
        )
    };
    assert!(
        matches!(run(start()), Err(Error::Slot(SlotLookupError::MissingRequired(input))) if input == "recipient")
    );
    let name = "corporate".try_into().unwrap();
    let slot = Slot {
        type_id: "Text".into(),
        value: text("committee@example.invalid"),
    };
    h.domain.slots.lock().unwrap().insert(name, slot);
    run(start()).unwrap();
    let saved = std::mem::take(&mut *h.domain.slots.lock().unwrap());
    assert!(
        matches!(run(exec.poll(&id, 0)), Err(Error::Slot(SlotLookupError::MissingRequired(input))) if input == "recipient")
    );
    assert_eq!(run(exec.status(&id)).unwrap(), ready_at("send"));
    *h.domain.slots.lock().unwrap() = saved;
    let action = pending(poll(&exec, &id));
    drop(exec);
    plugins[0].nodes[0].slot_requirements.clear();
    let (exec, ingress) = h.wire(plugins);
    assert!(matches!(run(exec.poll(&id, 0)), Err(Error::CatalogChanged)));
    assert!(matches!(
        run(ingress.decide(&action, ApprovalVerdict::Approved)),
        Err(Error::CatalogChanged)
    ));
    assert!(h.journal.outbound("mail").is_empty());
}

#[path = "support/slots.rs"]
mod slots;

#[test]
fn tag_branch_selects_the_named_route_in_the_live_executor() {
    use cynosure_flow_executor::checker::{Registry, check_json};
    for (tag, payload, target) in [
        ("continue", None, "next"),
        ("review", Some(Box::new(text("synthetic"))), "inspect"),
    ] {
        let h = Harness::default();
        let (exec, _) = h.wire(vec![]);
        let id = RunId(format!("tag-{tag}"));
        let checked = check_json(
            r#"{
          "trigger":{"kind":"manual"},"entry":"branch",
          "nodes":{
            "branch":{"kind":"tag_branch","variants":{"continue":null,"review":{"kind":"text"}}},
            "inspect":{"kind":"timer","delay":{"amount":1,"unit":"milliseconds"}},
            "next":{"kind":"timer","delay":{"amount":1,"unit":"milliseconds"}}
          },
          "control_edges":{
            "continue":{"from":"branch","to":"next","route":{"tag":"continue"}},
            "review":{"from":"branch","to":"inspect","route":{"tag":"review"}}
          },"data_edges":[]
        }"#,
            &Registry::default(),
        )
        .unwrap();
        let input = Value::Sum {
            variant: tag.into(),
            payload,
        };
        assert_eq!(
            run(exec.start(
                id.clone(),
                checked.flow,
                Start::Manual(Bindings::from([("condition".into(), input)]))
            ))
            .unwrap(),
            ready_at("branch")
        );
        assert_eq!(poll(&exec, &id), ready_at(target));
    }
}

#[test]
fn approved_grace_releases_exact_frozen_request_once_at_deadline_after_restart() {
    let h = Harness::default();
    let (flow, plugins) = required_send();
    let (exec, approvals) = h.wire(plugins.clone());
    let id = RunId("held-send".into());
    let inputs = Bindings::from([("recipient".into(), recipient("committee"))]);
    run(exec.start(id.clone(), flow, Start::Manual(inputs))).unwrap();
    let action = pending(poll(&exec, &id));
    let mut altered = action.clone();
    altered
        .inputs
        .insert("recipient".into(), recipient("fixed:other@example.invalid"));
    assert_eq!(
        run(approvals.grace(&altered, 10, 20, true)).unwrap(),
        ApprovalOutcome::Ignored
    );
    assert!(matches!(
        run(approvals.grace(&action, 20, 20, true)),
        Err(Error::Validation(_))
    ));
    assert_eq!(
        run(approvals.grace(&action, 10, 20, true)).unwrap(),
        ApprovalOutcome::Applied
    );
    drop((exec, approvals));
    *h.domain.recipient.lock().unwrap() = Some(EntityId("fixed:changed@example.invalid".into()));
    let (exec, approvals) = h.wire(plugins);
    let held = Status::ApprovalGrace {
        request: action.clone(),
        due_ms: 20,
        approved: true,
    };
    assert_eq!(run(exec.status(&id)).unwrap(), held);
    assert_eq!(
        run(approvals.grace(&action, 11, 30, false)).unwrap(),
        ApprovalOutcome::Ignored
    );
    assert_eq!(
        run(approvals.decide(&action, ApprovalVerdict::Approved)).unwrap(),
        ApprovalOutcome::Ignored
    );
    let early = run(exec.poll(&id, 19)).unwrap();
    assert_eq!(early.status, held);
    assert!(!early.progressed);
    assert!(run(exec.approval_decisions(&id)).unwrap().is_empty());
    assert!(h.journal.outbound("mail").is_empty());
    assert_eq!(
        run(approvals.revise(&action, 20, None)).unwrap(),
        ApprovalOutcome::Ignored
    );
    h.journal.conflict();
    assert!(matches!(run(exec.poll(&id, 20)), Err(Error::Conflict)));
    assert_eq!(run(exec.status(&id)).unwrap(), held);
    assert!(h.journal.outbound("mail").is_empty());
    assert!(run(exec.approval_decisions(&id)).unwrap().is_empty());
    let settled = run(exec.poll(&id, 20)).unwrap();
    assert!(settled.progressed);
    assert_eq!(waiting_reply(settled.status), action);
    let commit = h.journal.last();
    assert_eq!(commit.state["decisions"][0]["verdict"], "approved");
    assert_eq!(commit.outbox[0].inputs, action.inputs);
    assert_eq!(commit.outbox[0].invocation, action.invocation);
    assert!(!run(exec.poll(&id, 21)).unwrap().progressed);
    assert_eq!(h.journal.outbound("mail").len(), 1);
    assert!(
        run(exec.approval_result(&action.invocation))
            .unwrap()
            .is_none()
    );
    let mut other = action.clone();
    other.invocation.invocation.0.push_str("-superseded");
    h.journal.reply("mail", &other, Bindings::new());
    assert!(run(exec.poll(&id, 22)).unwrap().progressed);
    assert!(
        run(exec.approval_result(&action.invocation))
            .unwrap()
            .is_none()
    );
    h.journal.reply("mail", &action, Bindings::new());
    assert!(matches!(
        run(exec.poll(&id, 26)).unwrap().status,
        Status::Completed { .. }
    ));
    let result = run(exec.approval_result(&action.invocation))
        .unwrap()
        .unwrap();
    assert!(result.succeeded);
    assert_eq!(result.request, action);
    assert_eq!(result.observed_at_ms, 26);
}

#[test]
fn exact_failure_does_not_become_success_or_restore_change() {
    let h = Harness::default();
    let (flow, plugins) = required_send();
    let (exec, approvals) = h.wire(plugins);
    let id = RunId("failed-exact-effect".into());
    let inputs = Bindings::from([("recipient".into(), recipient("committee"))]);
    run(exec.start(id.clone(), flow, Start::Manual(inputs))).unwrap();
    let action = pending(poll(&exec, &id));
    assert_eq!(
        run(approvals.grace(&action, 10, 20, true)).unwrap(),
        ApprovalOutcome::Applied
    );
    run(exec.poll(&id, 20)).unwrap();
    h.journal.inbound(
        "mail",
        Payload::Result {
            invocation: action.invocation.clone(),
            outcome: NodeOutcome::Failed {
                message: "synthetic failure".into(),
            },
        },
    );
    assert!(matches!(
        run(exec.poll(&id, 24)).unwrap().status,
        Status::Failed { .. }
    ));
    let result = run(exec.approval_result(&action.invocation))
        .unwrap()
        .unwrap();
    assert!(!result.succeeded);
    assert_eq!(result.observed_at_ms, 24);
    assert_eq!(
        run(approvals.revise(&action, 25, None)).unwrap(),
        ApprovalOutcome::Ignored
    );
    assert_eq!(h.journal.outbound("mail").len(), 1);
}

#[test]
fn undo_and_edit_replace_the_pending_invocation_without_dispatch() {
    let h = Harness::default();
    let (mut flow, _) = required_send();
    let mail = plugin(
        "mail",
        "send",
        Ports::from([("body".into(), Type::Text)]),
        Ports::new(),
        CapabilityApproval::Required,
    );
    let Node::Plugin { node, .. } = flow.nodes.get_mut("send").unwrap() else {
        unreachable!()
    };
    *node = mail.nodes[0].key.clone();
    let (exec, approvals) = h.wire(vec![mail]);
    let id = RunId("revise-send".into());
    let body = |text: &str| Bindings::from([("body".into(), Value::Text(text.into()))]);
    run(exec.start(id.clone(), flow, Start::Manual(body("first")))).unwrap();
    let original = pending(poll(&exec, &id));
    assert_eq!(
        run(approvals.grace(&original, 10, 20, false)).unwrap(),
        ApprovalOutcome::Applied
    );
    assert_eq!(
        run(exec.status(&id)).unwrap(),
        Status::ApprovalGrace {
            request: original.clone(),
            due_ms: 20,
            approved: false
        }
    );
    assert_eq!(
        run(approvals.decide(&original, ApprovalVerdict::Approved)).unwrap(),
        ApprovalOutcome::Ignored
    );
    h.journal.conflict();
    assert!(matches!(
        run(approvals.revise(&original, 12, None)),
        Err(Error::Conflict)
    ));
    assert_eq!(
        run(approvals.revise(&original, 13, None)).unwrap(),
        ApprovalOutcome::Applied
    );
    let reopened = pending(run(exec.status(&id)).unwrap());
    assert_eq!(reopened.inputs, original.inputs);
    assert_ne!(reopened.invocation, original.invocation);
    assert_eq!(
        run(approvals.decide(&original, ApprovalVerdict::Approved)).unwrap(),
        ApprovalOutcome::Ignored
    );
    assert_eq!(
        run(approvals.grace(&reopened, 14, 20, true)).unwrap(),
        ApprovalOutcome::Applied
    );
    assert!(matches!(
        run(approvals.revise(&reopened, 15, Some(Bindings::new()))),
        Err(Error::Validation(_))
    ));
    assert_eq!(
        run(approvals.revise(&reopened, 19, Some(body("edited")))).unwrap(),
        ApprovalOutcome::Applied
    );
    let edited = pending(run(exec.status(&id)).unwrap());
    assert_eq!(edited.inputs, body("edited"));
    assert_ne!(edited.invocation, reopened.invocation);
    assert_eq!(
        run(approvals.grace(&reopened, 20, 30, true)).unwrap(),
        ApprovalOutcome::Ignored
    );
    assert!(!run(exec.poll(&id, 20)).unwrap().progressed);
    assert!(h.journal.outbound("mail").is_empty());
    assert_eq!(
        run(approvals.grace(&edited, 20, 30, false)).unwrap(),
        ApprovalOutcome::Applied
    );
    assert!(!run(exec.poll(&id, 29)).unwrap().progressed);
    assert_eq!(run(exec.poll(&id, 30)).unwrap().status, Status::Denied);
    assert_eq!(
        run(approvals.revise(&edited, 30, None)).unwrap(),
        ApprovalOutcome::Ignored
    );
    let decisions = run(exec.approval_decisions(&id)).unwrap();
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].invocation, edited.invocation);
    assert_eq!(decisions[0].verdict, ApprovalVerdict::Denied);
    assert!(h.journal.outbound("mail").is_empty());
}
