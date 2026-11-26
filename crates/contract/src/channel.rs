//! Durable plugin stream envelopes and invocation correlation.

use serde::{Deserialize, Serialize};

use crate::{
    plugin::{EventName, PluginId},
    types::{Bindings, Value},
};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RunId(pub String);

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct InvocationId(pub String);

/// A run stays the same through restarts and cycles. Allocate a fresh
/// invocation ID within the run for each node activation, even on a revisit
/// to the same graph node. Persist the ID before publishing a request; retries
/// or replay of that activation reuse it. A reply must echo this pair; the
/// executor must also match the expected plugin and pending phase. Neither a
/// graph node name nor a channel sequence is an invocation identity.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct InvocationRef {
    pub run: RunId,
    pub invocation: InvocationId,
}

/// Directions are named from the core's point of view.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Inbound,
    Outbound,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StreamKey {
    pub plugin: PluginId,
    pub direction: Direction,
}

/// The sequence is assigned by the journal, independently per stream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    pub stream: StreamKey,
    pub sequence: u64,
    pub payload: Payload,
}

/// Validate direction, authenticated plugin identity, and registered types at
/// the channel boundary. Deserializing this enum does none of those checks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Payload {
    /// Outbound. `node` is the registered name within the stream's plugin.
    Command {
        invocation: InvocationRef,
        node: String,
        inputs: Bindings,
    },
    /// Inbound. The pending command supplies the expected output port types.
    Result {
        invocation: InvocationRef,
        outcome: NodeOutcome,
    },
    /// Inbound notification, not a completion or an approval. A trigger event
    /// may predate the run; only run-scoped notifications carry a run ID.
    Event {
        event: EventName,
        run: Option<RunId>,
        value: Value,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum NodeOutcome {
    Succeeded { outputs: Bindings },
    Failed { message: String },
}
