use cynosure_contract::{
    approval::{ApprovalDecision, ApprovalVerdict, CapabilityApproval},
    channel::{Direction, Envelope, InvocationId, InvocationRef, NodeOutcome, Payload, RunId},
    flow::{ControlRoute, Flow, Node},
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
