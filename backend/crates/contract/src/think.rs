//! Shared model call surface: the executor calls it and the client implements
//! it. The executor can also use an in-process fake without provider code.

use serde::{Deserialize, Serialize};

use crate::{
    ContractFuture,
    channel::InvocationRef,
    slot::MemoryEdit,
    types::{Bindings, Ports, Type, Value},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThinkSpec {
    pub task: String,
    pub inputs: Ports,
    pub response: Type,
    /// Reasoning effort for this step. `None` keeps the adapter's default;
    /// an adapter without reasoning controls ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
}

/// Agent instructions are versioned workflow data.
pub fn valid_agent_instruction(instruction: &str) -> bool {
    !instruction.trim().is_empty()
        && instruction.chars().count() <= 2000
        && !instruction
            .chars()
            .any(|c| c.is_control() && !c.is_whitespace())
}

/// Provider-neutral reasoning effort of one step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    Low,
    Medium,
    High,
}

impl Effort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThinkRequest {
    /// Host-selected display name for a conversational reply. Kept separate
    /// from task and input text so provider adapters can set the identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_name: Option<String>,
    pub invocation: InvocationRef,
    pub spec: ThinkSpec,
    /// Values resolved by the executor against the spec's input ports.
    pub inputs: Bindings,
}

/// Token counts the provider reported for one call. Reasoning tokens are
/// part of the output count when the provider reports them at all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThinkUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: Option<u64>,
}

impl ThinkUsage {
    pub fn add(&mut self, other: ThinkUsage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.reasoning_tokens = match (self.reasoning_tokens, other.reasoning_tokens) {
            (None, None) => None,
            (a, b) => Some(a.unwrap_or(0) + b.unwrap_or(0)),
        };
    }
}

/// A model reply with the usage the provider reported, if any.
#[derive(Clone, Debug, PartialEq)]
pub struct Metered {
    pub value: Value,
    pub usage: Option<ThinkUsage>,
}

pub enum ChatAnswer {
    Reply(Value),
    Edit(MemoryEdit),
}

/// A structured model call, not a dispatch or an approval source. The adapter
/// translates the response type into its provider's schema and returns a
/// conforming typed value or an error (including unsupported schemas and
/// invalid responses). A call may be retried with the same invocation; this
/// does not imply provider deduplication or deterministic model output. The
/// executor checkpoints the accepted value before advancing control.
pub trait Think: Send + Sync {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value>;

    /// Produce an ordinary reply or submit a proposed memory edit for the host.
    fn chat(&self, request: ThinkRequest) -> ContractFuture<'_, ChatAnswer> {
        Box::pin(async move { Ok(ChatAnswer::Reply(self.think(request).await?)) })
    }

    /// Investigate with the installed read-only tools and submit a typed
    /// result, with bounded correction attempts before returning an error.
    fn agent(&self, _: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async { Err("workflow agent is not installed".into()) })
    }

    /// The same call, also returning token usage. Adapters that cannot
    /// report usage keep this default; wrappers forward it.
    fn think_metered(&self, request: ThinkRequest) -> ContractFuture<'_, Metered> {
        Box::pin(async move {
            Ok(Metered {
                value: self.think(request).await?,
                usage: None,
            })
        })
    }
}
