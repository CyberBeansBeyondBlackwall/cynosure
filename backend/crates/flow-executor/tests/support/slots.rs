use super::*;
use cynosure_contract::{
    ContractFuture,
    channel::InvocationRef,
    flow::{DataEdge, PortRef, SlotNameOverride},
    slot::{
        Slot, SlotChange, SlotName, SlotReadSpec, SlotRequirement, SlotSelector, SlotWrite,
        SlotWriteReceipt, SlotWriteSpec, SlotWriter,
    },
};
use cynosure_flow_executor::{ApprovalIngress, SlotLookupError};
use std::{
    future::ready,
    sync::{Arc, Mutex},
};

fn name(name: &str) -> SlotName {
    name.try_into().unwrap()
}

fn set(h: &Harness, key: &str, value: Value) {
    h.domain.slots.lock().unwrap().insert(
        name(key),
        Slot {
            type_id: "Text".into(),
            value,
        },
    );
}

fn one(node: Node) -> Flow {
    Flow {
        title: None,
        trigger: Trigger::Manual,
        entry: "entry".into(),
        nodes: BTreeMap::from([("entry".into(), node)]),
        control_edges: BTreeMap::new(),
        data_edges: vec![],
        titles: Default::default(),
    }
}

fn read(slot: Option<&str>, schema: Type) -> Node {
    Node::SlotRead {
        spec: SlotReadSpec {
            selector: SlotSelector {
                name: slot.map(name),
                type_id: "Text".into(),
            },
            value_schema: schema,
        },
    }
}

#[test]
fn named_read_checkpoints_a_fresh_value_for_literal_dispatch() {
    let h = Harness::default();
    set(&h, "corporate", text("old"));
    set(&h, "personal", text("personal"));
    let plugins = vec![plugin(
        "mail",
        "send",
        Ports::from([("destination".into(), Type::Optional(Box::new(Type::Text)))]),
        Ports::new(),
        CapabilityApproval::Required,
    )];
    let mut flow = one(read(Some("corporate"), Type::Text));
    flow.nodes.insert(
        "send".into(),
        Node::Plugin {
            node: plugins[0].nodes[0].key.clone(),
            add_approval: false,
            overrides: vec![],
        },
    );
    flow.control_edges.insert(
        "next".into(),
        ControlEdge {
            from: "entry".into(),
            to: "send".into(),
            route: ControlRoute::Next,
        },
    );
    flow.data_edges.push(DataEdge {
        from: PortRef {
            node: "entry".into(),
            port: "value".into(),
        },
        to: PortRef {
            node: "send".into(),
            port: "destination".into(),
        },
        on: None,
    });
    let (exec, _) = h.wire(plugins.clone());
    let id = RunId("named-read".into());
    run(exec.start(
        id.clone(),
        flow,
        Start::Manual(Bindings::from([("entity".into(), recipient("committee"))])),
    ))
    .unwrap();
    set(&h, "corporate", text("pinned@example.invalid"));
    assert_eq!(poll(&exec, &id), ready_at("send"));
    drop(exec);
    set(&h, "corporate", text("changed"));
    let (exec, approvals) = h.wire(plugins);
    let request = pending(poll(&exec, &id));
    assert_eq!(
        request.inputs["destination"],
        Value::Optional(Some(Box::new(text("pinned@example.invalid"))))
    );
    assert_eq!(
        run(approvals.decide(&request, ApprovalVerdict::Approved)).unwrap(),
        ApprovalOutcome::Applied
    );
    assert_eq!(h.journal.last().outbox[0].inputs, request.inputs);
}

#[test]
fn read_distinguishes_missing_invalid_and_ambiguous() {
    let h = Harness::default();
    set(&h, "a", text("a"));
    set(&h, "b", Value::Bool(true));
    let (exec, _) = h.wire(vec![]);
    assert!(matches!(
        exec.validate_flow(one(read(Some("a"), Type::Bool))),
        Err(Error::Slot(SlotLookupError::Invalid(_)))
    ));
    for (id, slot) in [
        ("missing", Some("c")),
        ("invalid", Some("b")),
        ("ambiguous", None),
    ] {
        let id = RunId(id.into());
        run(exec.start(
            id.clone(),
            one(read(slot, Type::Text)),
            Start::Manual(Bindings::from([("entity".into(), recipient("committee"))])),
        ))
        .unwrap();
        let result = run(exec.poll(&id, 0));
        match id.0.as_str() {
            "missing" => assert_eq!(
                result.unwrap().status,
                Status::Completed {
                    outputs: Bindings::from([("value".into(), Value::Optional(None))])
                }
            ),
            "invalid" => assert!(matches!(
                result,
                Err(Error::Slot(SlotLookupError::Invalid(_)))
            )),
            _ => assert!(
                matches!(result, Err(Error::Slot(SlotLookupError::Ambiguous(names))) if names == [name("a"), name("b")])
            ),
        }
        assert!(h.journal.last().outbox.is_empty());
    }
}

fn sender(
    h: &Harness,
    approval: CapabilityApproval,
) -> (
    Executor,
    ApprovalIngress,
    cynosure_contract::plugin::NodeKey,
) {
    let mut mail = plugin(
        "mail",
        "send",
        Ports::from([("recipient".into(), Type::EntityRef)]),
        Ports::new(),
        approval,
    );
    let key = mail.nodes[0].key.clone();
    mail.nodes[0].slot_requirements.push(SlotRequirement {
        input: "recipient".into(),
        type_id: "Text".into(),
    });
    let (exec, ingress) = h.wire(vec![mail]);
    (exec, ingress, key)
}

#[test]
fn overrides_can_only_narrow_declared_requirements_and_do_not_waive_approval() {
    let h = Harness::default();
    set(&h, "corporate", text("corp@example.invalid"));
    set(&h, "personal", text("personal@example.invalid"));
    *h.domain.allow_slot_dispatch.lock().unwrap() = true;
    let (exec, ingress, key) = sender(&h, CapabilityApproval::Required);
    let flow = |input: &str, type_id: &str| {
        one(Node::Plugin {
            node: key.clone(),
            add_approval: false,
            overrides: vec![SlotNameOverride {
                input: input.into(),
                type_id: type_id.into(),
                name: name("corporate"),
            }],
        })
    };
    assert!(exec.validate_flow(flow("recipient", "Endpoint")).is_err()); // structurally equal but not declared
    assert!(exec.validate_flow(flow("other", "Text")).is_err());
    let inputs = || {
        Start::Manual(Bindings::from([(
            "recipient".into(),
            recipient("committee"),
        )]))
    };
    let id = RunId("named-approval".into());
    run(exec.start(id.clone(), flow("recipient", "Text"), inputs())).unwrap();
    let request = pending(poll(&exec, &id));
    assert_eq!(
        request.inputs["recipient"],
        recipient("fixed:corp@example.invalid")
    );
    assert!(h.journal.outbound("mail").is_empty());
    h.domain.slots.lock().unwrap().remove("corporate");
    assert!(matches!(
        run(ingress.decide(&request, ApprovalVerdict::Approved)),
        Err(Error::Slot(SlotLookupError::MissingRequired(_)))
    ));
    assert!(h.journal.outbound("mail").is_empty());
    set(&h, "corporate", text("new@example.invalid"));
    drop((exec, ingress));
    let (_, ingress, _) = sender(&h, CapabilityApproval::Required);
    assert_eq!(
        run(ingress.decide(&request, ApprovalVerdict::Approved)).unwrap(),
        ApprovalOutcome::Applied
    );
    assert_eq!(h.journal.last().outbox[0].inputs, request.inputs);
}

#[test]
fn unnamed_requirements_recheck_fresh_slots_and_unsupported_dispatch_fails_closed() {
    let h = Harness::default();
    let (exec, _, node) = sender(&h, CapabilityApproval::NotRequired);
    set(&h, "corporate", text("first"));
    let id = RunId("unnamed".into());
    run(exec.start(
        id.clone(),
        one(Node::Plugin {
            node,
            add_approval: false,
            overrides: vec![],
        }),
        Start::Manual(Bindings::from([(
            "recipient".into(),
            recipient("committee"),
        )])),
    ))
    .unwrap();
    set(&h, "personal", text("second"));
    assert!(
        matches!(run(exec.poll(&id, 0)), Err(Error::Slot(SlotLookupError::Ambiguous(names))) if names == [name("corporate"), name("personal")])
    );
    assert!(h.journal.outbound("mail").is_empty());
    h.domain.slots.lock().unwrap().remove("personal");
    assert!(
        matches!(run(exec.poll(&id, 0)), Err(Error::Validation(reason)) if reason.contains("cannot honor"))
    );
    assert!(h.journal.outbound("mail").is_empty());
    *h.domain.allow_slot_dispatch.lock().unwrap() = true;
    let request = waiting_reply(poll(&exec, &id));
    assert_eq!(request.inputs["recipient"], recipient("fixed:first"));
    assert_eq!(h.journal.last().outbox[0].inputs, request.inputs);
}

#[derive(Default)]
struct Writer {
    calls: Mutex<Vec<(InvocationRef, SlotWrite)>>,
    bad_receipt: bool,
}

impl SlotWriter for Writer {
    fn write(
        &self,
        invocation: InvocationRef,
        request: SlotWrite,
    ) -> ContractFuture<'_, SlotWriteReceipt> {
        let mut calls = self.calls.lock().unwrap();
        // Commit-time rejection is a writer responsibility. The executor must
        // propagate it, not redirect the request or checkpoint success.
        let receipt = match &request.change {
            SlotChange::Set { entity, .. } if entity.0 == "retired" => {
                Err(std::io::Error::other("retired entity").into())
            }
            SlotChange::Create {} if !self.bad_receipt => Ok(SlotWriteReceipt::Created {
                entity: EntityId("new-uuid".into()),
                event: 7,
            }),
            _ => Ok(SlotWriteReceipt::Written { event: 8 }),
        };
        calls.push((invocation, request));
        Box::pin(ready(receipt))
    }
}

#[test]
fn writes_replay_the_persisted_invocation_and_checkpoint_the_create_receipt() {
    let h = Harness::default();
    let writer = Arc::new(Writer::default());
    let (exec, _) = h.wire(vec![]);
    let flow = one(Node::SlotWrite {
        spec: SlotWriteSpec::Create {},
    });
    assert!(exec.validate_flow(flow.clone()).is_err());
    let exec = exec.with_slot_writer(writer.clone());
    let id = RunId("create".into());
    run(exec.start(
        id.clone(),
        flow,
        Start::Manual(Bindings::from([("source".into(), text("src"))])),
    ))
    .unwrap();
    h.journal.conflict();
    assert!(matches!(run(exec.poll(&id, 0)), Err(Error::Conflict)));
    drop(exec);
    let (exec, _) = h.wire(vec![]);
    let exec = exec.with_slot_writer(writer.clone());
    let outputs = Bindings::from([
        ("entity".into(), recipient("new-uuid")),
        ("event".into(), Value::Number(7.into())),
    ]);
    assert_eq!(
        poll(&exec, &id),
        Status::Completed {
            outputs: outputs.clone()
        }
    );
    assert_eq!(
        run(exec.status(&id)).unwrap(),
        Status::Completed { outputs }
    );
    let calls = writer.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], calls[1]);
    assert_eq!(calls[0].0.run, id);
    assert_eq!(
        calls[0].1,
        SlotWrite {
            source: "src".into(),
            change: SlotChange::Create {}
        }
    );
}

#[test]
fn writes_respect_catalog_inputs_writer_rejection_and_receipt_shape() {
    let h = Harness::default();
    let writer = Arc::new(Writer {
        bad_receipt: true,
        ..Writer::default()
    });
    let (exec, _) = h.wire(vec![]);
    let exec = exec.with_slot_writer(writer.clone());
    let set = |type_id: &str| {
        one(Node::SlotWrite {
            spec: SlotWriteSpec::Set {
                name: name("summary"),
                type_id: type_id.into(),
            },
        })
    };
    assert!(matches!(
        exec.validate_flow(set("invalid")),
        Err(Error::Slot(SlotLookupError::Invalid(_)))
    ));
    let inputs = |entity, value| {
        Start::Manual(Bindings::from([
            ("entity".into(), recipient(entity)),
            ("source".into(), text("src")),
            ("value".into(), value),
        ]))
    };
    assert!(
        run(exec.start(
            RunId("wrong-type".into()),
            set("Text"),
            inputs("new-uuid", Value::Bool(false))
        ))
        .is_err()
    );
    assert!(writer.calls.lock().unwrap().is_empty());
    for entity in ["new-uuid", "retired"] {
        let id = RunId(entity.into());
        run(exec.start(id.clone(), set("Text"), inputs(entity, text("brief")))).unwrap();
        if entity == "retired" {
            assert!(
                matches!(run(exec.poll(&id, 0)), Err(Error::SlotWrite(err)) if err.to_string() == "retired entity")
            );
            assert_eq!(run(exec.status(&id)).unwrap(), ready_at("entry"));
        } else {
            assert_eq!(
                poll(&exec, &id),
                Status::Completed {
                    outputs: Bindings::from([("event".into(), Value::Number(8.into()))])
                }
            );
        }
    }
    let id = RunId("bad-receipt".into());
    run(exec.start(
        id.clone(),
        one(Node::SlotWrite {
            spec: SlotWriteSpec::Create {},
        }),
        Start::Manual(Bindings::from([("source".into(), text("src"))])),
    ))
    .unwrap();
    assert!(matches!(run(exec.poll(&id, 0)), Err(Error::Validation(_))));
    assert_eq!(run(exec.status(&id)).unwrap(), ready_at("entry"));
    assert!(h.journal.last().outbox.is_empty());
}

#[test]
fn approval_does_not_follow_an_unnamed_requirement_to_a_different_slot() {
    let h = Harness::default();
    set(&h, "corporate", text("same@example.invalid"));
    *h.domain.allow_slot_dispatch.lock().unwrap() = true;
    let (exec, ingress, node) = sender(&h, CapabilityApproval::Required);
    let id = RunId("replaced-selection".into());
    run(exec.start(
        id.clone(),
        one(Node::Plugin {
            node,
            add_approval: false,
            overrides: vec![],
        }),
        Start::Manual(Bindings::from([(
            "recipient".into(),
            recipient("committee"),
        )])),
    ))
    .unwrap();
    let request = pending(poll(&exec, &id));
    h.domain.slots.lock().unwrap().remove("corporate");
    set(&h, "personal", text("same@example.invalid"));
    assert!(matches!(
        run(ingress.decide(&request, ApprovalVerdict::Approved)),
        Err(Error::Slot(SlotLookupError::Invalid(_)))
    ));
    assert!(h.journal.outbound("mail").is_empty());
    assert_eq!(pending(run(exec.status(&id)).unwrap()), request);

    assert_eq!(
        run(ingress.grace(&request, 0, 10, true)).unwrap(),
        ApprovalOutcome::Applied
    );
    assert!(matches!(
        run(exec.poll(&id, 10)),
        Err(Error::Slot(SlotLookupError::Invalid(_)))
    ));
    assert!(h.journal.outbound("mail").is_empty());
    assert!(run(exec.approval_decisions(&id)).unwrap().is_empty());
    h.domain.slots.lock().unwrap().remove("personal");
    set(&h, "corporate", text("different@example.invalid"));
    assert_eq!(
        run(exec.poll(&id, 11)).unwrap().status,
        Status::AwaitingReply {
            request: request.clone()
        }
    );
    assert_eq!(h.journal.last().outbox[0].inputs, request.inputs);
}
