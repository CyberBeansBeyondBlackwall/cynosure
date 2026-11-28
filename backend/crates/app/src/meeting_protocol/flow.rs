use cynosure_contract::{
    flow::{
        ControlEdge,
        ControlRoute::{False, Next, True},
        DataEdge, Flow, Node, PortRef, Trigger,
    },
    think::ThinkSpec,
    types::Type,
};

use super::{
    ENDED, TRIGGER, key,
    model::{self, EXTRACT, REVISE},
};
use crate::web_ask;

pub(super) fn silence() -> Flow {
    Flow {
        title: None,
        trigger: Trigger::PluginEvent {
            plugin: TRIGGER.into(),
            event: ENDED.into(),
        },
        entry: "notify_silence".into(),
        nodes: [(
            "notify_silence".into(),
            Node::Plugin {
                node: key("notify_silence"),
                add_approval: false,
                overrides: vec![],
            },
        )]
        .into(),
        control_edges: Default::default(),
        data_edges: vec![],
        titles: Default::default(),
    }
}

pub(super) fn flow() -> Flow {
    let plugin = |name| Node::Plugin {
        node: key(name),
        add_approval: false,
        overrides: vec![],
    };
    let think = |task: String, inputs: &[(&str, Type)]| Node::Think {
        spec: ThinkSpec {
            effort: None,
            task,
            inputs: inputs
                .iter()
                .map(|(s, t)| ((*s).into(), t.clone()))
                .collect(),
            response: model::grounded_type(),
        },
    };
    let mut flow = Flow {
        title: None,
        trigger: Trigger::PluginEvent {
            plugin: TRIGGER.into(),
            event: ENDED.into(),
        },
        entry: "prepare".into(),
        nodes: [
            ("prepare", plugin("prepare")),
            (
                "extract",
                think(
                    EXTRACT.into(),
                    &[("transcript", Type::Text), ("event", model::event_type())],
                ),
            ),
            ("render", plugin("render")),
            (
                "ask",
                Node::Plugin {
                    node: web_ask::registration().key,
                    add_approval: false,
                    overrides: vec![],
                },
            ),
            ("review", plugin("review")),
            ("commented", Node::Branch),
            (
                "revise",
                think(
                    format!("{EXTRACT}\n{REVISE}"),
                    &[
                        ("transcript", Type::Text),
                        ("previous", model::output_type()),
                        ("event", model::event_type()),
                        ("comment", Type::Text),
                    ],
                ),
            ),
            ("accepted", Node::Branch),
            ("simulate_mail", plugin("simulate_mail")),
            ("record_tasks", plugin("record_tasks")),
            ("rejected", plugin("rejected")),
        ]
        .into_iter()
        .map(|(name, n)| (name.into(), n))
        .collect(),
        control_edges: Default::default(),
        data_edges: vec![],
        titles: Default::default(),
    };
    for (from, to, route) in [
        ("prepare", "extract", Next),
        ("extract", "render", Next),
        ("render", "ask", Next),
        ("ask", "review", Next),
        ("review", "commented", Next),
        ("commented", "revise", True),
        ("revise", "render", Next),
        ("commented", "accepted", False),
        ("accepted", "simulate_mail", True),
        ("accepted", "rejected", False),
        ("simulate_mail", "record_tasks", Next),
    ] {
        flow.control_edges.insert(
            edge(from, to),
            ControlEdge {
                from: from.into(),
                to: to.into(),
                route,
            },
        );
    }
    for (from, out, to, input) in [
        ("prepare", "transcript", "extract", "transcript"),
        ("prepare", "event", "extract", "event"),
        ("prepare", "event", "revise", "event"),
        ("prepare", "event", "render", "event"),
        ("render", "draft", "ask", "draft"),
        ("ask", "decision", "review", "decision"),
        ("review", "commented", "commented", "condition"),
        ("review", "accepted", "accepted", "condition"),
        ("review", "comment", "revise", "comment"),
        ("prepare", "transcript", "revise", "transcript"),
        ("render", "protocol", "revise", "previous"),
        ("render", "message", "simulate_mail", "message"),
        ("render", "protocol", "record_tasks", "protocol"),
        ("prepare", "event", "record_tasks", "event"),
    ] {
        data(&mut flow, from, out, to, input, None);
    }
    for from in ["extract", "revise"] {
        data(
            &mut flow,
            from,
            "result",
            "render",
            "protocol",
            Some(edge(from, "render")),
        );
    }
    flow
}

fn edge(from: &str, to: &str) -> String {
    format!("{from}:{to}")
}

fn data(flow: &mut Flow, from: &str, out: &str, to: &str, input: &str, on: Option<String>) {
    let port = |node: &str, port: &str| PortRef {
        node: node.into(),
        port: port.into(),
    };
    flow.data_edges.push(DataEdge {
        from: port(from, out),
        to: port(to, input),
        on,
    });
}
