//! Shared model call surface: the executor calls it and the client implements
//! it. The executor can also use an in-process fake without provider code.

use serde::{Deserialize, Serialize};

use crate::{
    ContractFuture,
    channel::InvocationRef,
    types::{Bindings, Ports, Type, Value},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThinkSpec {
    pub task: String,
    pub inputs: Ports,
    pub response: Type,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThinkRequest {
    pub invocation: InvocationRef,
    pub spec: ThinkSpec,
    /// Values resolved by the executor against the spec's input ports.
    pub inputs: Bindings,
}

/// A structured model call, not a dispatch or an approval source. The adapter
/// translates the response type into its provider's schema and returns a
/// conforming typed value or an error (including unsupported schemas and
/// invalid responses). A call may be retried with the same invocation; this
/// does not imply provider deduplication or deterministic model output. The
/// executor checkpoints the accepted value before advancing control.
pub trait Think: Send + Sync {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value>;
}
