//! Registration descriptors. The host supplies accepted registrations to the
//! executor independently of any generated flow or channel message.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    approval::CapabilityApproval,
    slot::SlotRequirement,
    types::{ComponentRequirement, Ports, Type},
};

pub type PluginId = String;
pub type EventName = String;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NodeKey {
    pub plugin: PluginId,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRegistration {
    pub key: NodeKey,
    pub inputs: Ports,
    pub outputs: Ports,
    pub component_requirements: Vec<ComponentRequirement>,
    /// Authoritative capability policy, never taken from flow data.
    pub approval: CapabilityApproval,
}

/// Trusted staging companion to `NodeRegistration`; not supplied by a flow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeSlotRequirements {
    pub key: NodeKey,
    pub requirements: Vec<SlotRequirement>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRegistration {
    pub plugin: PluginId,
    /// Node keys must name this plugin and be unique within it.
    pub nodes: Vec<NodeRegistration>,
    /// Payload schemas for unsolicited inbound events. Command and result
    /// schemas are the input and output ports of the registered node instead.
    pub events: BTreeMap<EventName, Type>,
}
