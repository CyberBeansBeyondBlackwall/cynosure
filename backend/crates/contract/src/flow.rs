//! Provisional authoring format, not a stable interchange or execution format.
//! A flow is inert data. Before running it, validate node and port references,
//! types, component requirements, and reachable routes against the accepted
//! plugin registrations. A cycle is not itself a validation error.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    plugin::{EventName, NodeKey, PluginId},
    slot::{SlotName, SlotReadSpec, SlotTypeId, SlotWriteSpec},
    think::ThinkSpec,
    types::{Bindings, DurationValue, PortName},
};

pub type NodeId = String;
pub type ControlEdgeId = String;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "FlowDocument", into = "FlowDocument")]
pub struct Flow {
    /// Optional display name for the whole scenario.
    pub title: Option<String>,
    pub trigger: Trigger,
    pub entry: NodeId,
    pub nodes: BTreeMap<NodeId, Node>,
    /// Optional short display titles in the user's words, such as
    /// «Напоминаю владельцу». In JSON each one is the `title` of its node.
    /// They never change what runs.
    pub titles: BTreeMap<NodeId, String>,
    pub control_edges: BTreeMap<ControlEdgeId, ControlEdge>,
    pub data_edges: Vec<DataEdge>,
}

/// The JSON shape of [`Flow`]: a title is written on its node.
#[derive(Serialize, Deserialize)]
struct FlowDocument {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    trigger: Trigger,
    entry: NodeId,
    nodes: BTreeMap<NodeId, TitledNode>,
    control_edges: BTreeMap<ControlEdgeId, ControlEdge>,
    data_edges: Vec<DataEdge>,
}

#[derive(Serialize, Deserialize)]
struct TitledNode {
    #[serde(flatten)]
    node: Node,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
}

impl From<FlowDocument> for Flow {
    fn from(document: FlowDocument) -> Self {
        let mut titles = BTreeMap::new();
        let nodes = document
            .nodes
            .into_iter()
            .map(|(id, titled)| {
                if let Some(title) = titled.title {
                    titles.insert(id.clone(), title);
                }
                (id, titled.node)
            })
            .collect();
        Self {
            title: document.title,
            trigger: document.trigger,
            entry: document.entry,
            nodes,
            titles,
            control_edges: document.control_edges,
            data_edges: document.data_edges,
        }
    }
}

impl From<Flow> for FlowDocument {
    fn from(mut flow: Flow) -> Self {
        let nodes = flow
            .nodes
            .into_iter()
            .map(|(id, node)| {
                let title = flow.titles.remove(&id);
                (id, TitledNode { node, title })
            })
            .collect();
        Self {
            title: flow.title,
            trigger: flow.trigger,
            entry: flow.entry,
            nodes,
            control_edges: flow.control_edges,
            data_edges: flow.data_edges,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Trigger {
    /// The caller supplies the entry node's typed input bindings.
    Manual,
    /// The registered event value feeds the entry node's `event` input.
    PluginEvent { plugin: PluginId, event: EventName },
    /// Schedule syntax and time-zone validation belong to the scheduler.
    Schedule {
        expression: String,
        time_zone: String,
    },
    /// A single scheduled occurrence at an RFC 3339 instant. The approved
    /// document supplies the entry bindings.
    Once {
        at: String,
        inputs: Bindings,
        /// Run when approved. The timestamp is the request time.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        on_approval: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Node {
    /// Uses the declared input ports and emits a single `result` port.
    Think { spec: ThinkSpec },
    /// Investigate a typed item and submit a result of the declared schema.
    Agent {
        item_type: crate::types::Type,
        instruction: String,
        output_schema: crate::types::Type,
    },
    /// End this path without an action.
    Finish,
    /// Read a fresh slot and emit its typed Optional value.
    SlotRead { spec: SlotReadSpec },
    /// Source-backed named-slot write with a durable invocation receipt.
    SlotWrite { spec: SlotWriteSpec },
    /// Reads a Bool from `condition` and selects a true or false control edge.
    Branch,
    /// Selects the named route for the tag of a closed sum on `condition`.
    /// Payloads are not unpacked; normal data edges may still carry the sum.
    TagBranch {
        variants: BTreeMap<String, Option<crate::types::Type>>,
    },
    /// Waits for a matching registered event and emits it on `event`.
    WaitForEvent { plugin: PluginId, event: EventName },
    /// Waits for at least this duration; the executor persists the deadline.
    Timer { delay: DurationValue },
    /// Uses ports, slot requirements, and mandatory approval from the
    /// registration, never from fields supplied by the flow.
    Plugin {
        node: NodeKey,
        /// An extra invocation gate; false does not disable mandatory approval.
        #[serde(default)]
        add_approval: bool,
        /// Optional exact names for trusted slot requirements.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        overrides: Vec<SlotNameOverride>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotNameOverride {
    pub input: PortName,
    pub type_id: SlotTypeId,
    pub name: SlotName,
}

/// Advances control after a node completes successfully; carries no values.
/// Each route may select at most one outgoing edge for a node. Branch nodes
/// require both true and false routes; tag branches require one route per tag.
/// Other nodes use next or terminate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlEdge {
    pub from: NodeId,
    pub to: NodeId,
    pub route: ControlRoute,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlRoute {
    Next,
    True,
    False,
    Tag(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortRef {
    pub node: NodeId,
    pub port: PortName,
}

/// Binds a typed output to an input; never activates the target. The source
/// value must come from the current control path in the same run. In a cycle
/// use the most recent source completion on that path, not an unrelated
/// activation or a cached value from another run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataEdge {
    pub from: PortRef,
    pub to: PortRef,
    /// If set, applies only when this control edge activates `to.node`.
    /// This permits alternate input sources on initial entry and loopback.
    /// Multiple active bindings for the same input are invalid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<ControlEdgeId>,
}
