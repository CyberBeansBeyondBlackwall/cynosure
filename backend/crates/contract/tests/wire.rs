use cynosure_contract::{
    approval::{ApprovalDecision, ApprovalVerdict, CapabilityApproval},
    channel::{Direction, Envelope, InvocationId, InvocationRef, NodeOutcome, Payload, RunId},
    flow::{ControlRoute, Flow, Node},
    plugin::NodeRegistration,
    types::Value,
};
use serde::{Serialize, de::DeserializeOwned};

fn round_trip<T: DeserializeOwned + Serialize>(fixture: &str) -> T {
    let parsed: T = serde_json::from_str(fixture).unwrap();
    assert_eq!(
        serde_json::to_value(&parsed).unwrap(),
        serde_json::from_str::<serde_json::Value>(fixture).unwrap(),
    );
    parsed
}

#[test]
fn cyclic_minutes_approval_flow_round_trips() {
    let flow: Flow = round_trip(include_str!("fixtures/minutes_approval.json"));
    let route = &flow.control_edges["route"];
    let revise = &flow.control_edges["request_revision"];
    let loopback = &flow.control_edges["repeat_review"];
    assert_eq!(
        (route.from.as_str(), route.to.as_str()),
        ("review", "route_review")
    );
    assert_eq!(revise.from, route.to);
    assert_eq!(revise.route, ControlRoute::False);
    assert_eq!(revise.to, loopback.from);
    assert_eq!(loopback.to, route.from);
    assert!(flow.data_edges.iter().any(|edge| {
        edge.from.node == "revise"
            && edge.to.node == "review"
            && edge.on.as_deref() == Some("repeat_review")
    }));
    assert_eq!(
        flow.control_edges["ready_to_distribute"].route,
        ControlRoute::True
    );
    assert!(matches!(
        flow.nodes["distribute"],
        Node::Plugin {
            add_approval: true,
            ..
        }
    ));
}

#[test]
fn typed_command_and_result_round_trip() {
    let [command, result]: [Envelope; 2] = round_trip(include_str!("fixtures/messages.json"));
    assert_eq!(command.stream.plugin, result.stream.plugin);
    assert_eq!(command.stream.direction, Direction::Outbound);
    assert_eq!(result.stream.direction, Direction::Inbound);

    let Payload::Command {
        invocation, inputs, ..
    } = command.payload
    else {
        panic!("expected a command");
    };
    let Payload::Result {
        invocation: echoed,
        outcome: NodeOutcome::Succeeded { outputs },
    } = result.payload
    else {
        panic!("expected a successful result");
    };
    assert_eq!(invocation, echoed);
    assert!(matches!(&inputs["draft"], Value::Text(_)));
    assert_eq!(outputs["draft"], inputs["draft"]);
    assert_eq!(outputs["ready"], Value::Bool(false));
}

#[test]
fn flow_can_add_but_not_remove_registered_approval() {
    assert!(CapabilityApproval::Required.requires_approval(false));
    assert!(CapabilityApproval::Required.requires_approval(true));
    assert!(CapabilityApproval::NotRequired.requires_approval(true));
    assert!(!CapabilityApproval::NotRequired.requires_approval(false));
}

#[test]
fn an_approval_decision_is_not_a_plugin_payload() {
    let decision = ApprovalDecision {
        invocation: InvocationRef {
            run: RunId("demo-minutes-1".into()),
            invocation: InvocationId("demo-distribute-1".into()),
        },
        verdict: ApprovalVerdict::Approved,
    };
    let decision = serde_json::to_value(decision).unwrap();
    assert!(serde_json::from_value::<Payload>(decision).is_err());
    assert!(
        serde_json::from_value::<Payload>(serde_json::json!({
            "kind": "approval_decision",
            "invocation": { "run": "demo-minutes-1", "invocation": "demo-distribute-1" },
            "verdict": "approved"
        }))
        .is_err()
    );
}

#[test]
fn plugin_registration_and_flow_use_one_named_slot_shape() {
    let registration: NodeRegistration = round_trip(
        r#"{
        "key": { "plugin": "demo-mail", "name": "send" },
        "inputs": { "recipient": { "kind": "entity_ref" } }, "outputs": {},
        "slot_requirements": [{ "input": "recipient", "type_id": "Contact" }],
        "approval": "required"
    }"#,
    );
    let node: Node = round_trip(
        r#"{
        "kind": "plugin", "node": { "plugin": "demo-mail", "name": "send" },
        "add_approval": false,
        "overrides": [{ "input": "recipient", "type_id": "Contact", "name": "corporate" }]
    }"#,
    );
    assert!(matches!(node, Node::Plugin { node, overrides, .. }
        if node == registration.key && overrides[0].type_id == registration.slot_requirements[0].type_id));

    let mut discarded = serde_json::to_value(registration).unwrap();
    discarded["component_requirements"] = serde_json::json!([]);
    assert!(serde_json::from_value::<NodeRegistration>(discarded).is_err());
    for kind in ["memory_write", "plugin_with_slots"] {
        assert!(serde_json::from_value::<Node>(serde_json::json!({ "kind": kind })).is_err());
    }
}
