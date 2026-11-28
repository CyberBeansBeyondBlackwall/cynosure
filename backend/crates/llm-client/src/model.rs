use std::{collections::HashSet, future::Future, pin::Pin};

use cynosure_contract::{
    think::{ThinkRequest, ThinkUsage},
    types::Value,
};
use serde_json::Value as Json;

use crate::{MemoryTool, ResearchStage, ThinkError};

pub(crate) const MAX_CALLS: usize = 8;
pub(crate) const MAX_CALL_ID_BYTES: usize = 128;

/// Provider correlation ID, echoed in the tool message but never audited.
#[derive(Clone, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub tool: MemoryTool,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ToolResult {
    pub call: ToolCall,
    /// `{"ok":true,"result":…}` or `{"ok":false,"error":…}`.
    pub output: Json,
}

/// Ordered results for one assistant turn. Each result retains its call.
pub type ToolTurn = Vec<ToolResult>;

pub enum Step {
    Calls(Vec<ToolCall>),
    Final(Value),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolMode {
    Allow,
    FinalOnly,
}

pub type StepFuture<'a> = Pin<Box<dyn Future<Output = Result<Step, ThinkError>> + Send + 'a>>;

/// One model turn over an in-memory transcript. No storage capability is
/// passed to this API; the caller alone decides whether to execute calls.
/// `Final` must match the response schema; `MemoryThink` rechecks that contract.
pub trait ModelStep: Send + Sync {
    fn step<'a>(
        &'a self,
        request: &'a ThinkRequest,
        history: &'a [ToolTurn],
        mode: ToolMode,
    ) -> StepFuture<'a>;

    #[doc(hidden)]
    fn step_with_context<'a>(
        &'a self,
        request: &'a ThinkRequest,
        history: &'a [ToolTurn],
        mode: ToolMode,
        _context: &'a mut ModelContext,
    ) -> StepFuture<'a> {
        self.step(request, history, mode)
    }
}

/// Opaque provider replay state, scoped to one MemoryThink invocation.
#[doc(hidden)]
#[derive(Default)]
pub struct ModelContext {
    pub(crate) mail: bool,
    pub(crate) edit: bool,
    pub(crate) history: bool,
    pub(crate) observe: bool,
    pub(crate) stage: ResearchStage,
    pub(crate) usage: Option<ThinkUsage>,
    pub(crate) responses: Vec<Vec<Json>>,
    pub(crate) inspect_tool_reply: bool,
    pub(crate) tool_correction: bool,
    pub(crate) tool_issue: Option<ToolReplyIssue>,
    // Rejected Responses items + their error outputs. No read history or
    // evidence is produced for them. Once a tool round completes, this prefix
    // is folded into its provider replay items so ordering survives later turns.
    pub(crate) rejected_items: Vec<Json>,
}

pub(crate) fn validate_calls(calls: &[ToolCall]) -> Result<(), ThinkError> {
    if calls.is_empty() || calls.len() > MAX_CALLS {
        return Err(ThinkError::InvalidToolCall);
    }
    let mut ids = HashSet::new();
    for call in calls {
        if call.id.is_empty() || call.id.len() > MAX_CALL_ID_BYTES || !ids.insert(&call.id) {
            return Err(ThinkError::InvalidToolCall);
        }
        call.tool.validate()?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(crate) enum ToolReplyIssue {
    Framing,
    Correlation,
    Unadvertised,
    ArgumentSchema,
    ArgumentSize,
    ArgumentLimits,
    BatchSize,
}

impl ToolReplyIssue {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Framing => "tool_call_framing",
            Self::Correlation => "tool_call_correlation",
            Self::Unadvertised => "tool_not_advertised",
            Self::ArgumentSchema => "tool_argument_schema",
            Self::ArgumentSize => "tool_argument_size",
            Self::ArgumentLimits => "tool_argument_limits",
            Self::BatchSize => "tool_batch_size",
        }
    }

    pub(crate) fn correctable(self) -> bool {
        matches!(
            self,
            Self::ArgumentSchema | Self::ArgumentSize | Self::ArgumentLimits | Self::BatchSize
        )
    }
}
