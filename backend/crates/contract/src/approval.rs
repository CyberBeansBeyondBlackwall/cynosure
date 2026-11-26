//! Approval is a runtime gate, not a branch condition.
//!
//! The executor resolves a capability against trusted registration, combines
//! its mandatory policy with the flow's additive requirement, and persists a
//! pending request with its exact invocation, target, and frozen inputs before
//! asking for a decision. No command for that invocation may be published
//! before approval. A material change to the action shown (including an effective
//! recipient resolved from an entity reference) requires a new invocation and
//! a new decision.
//!
//! Only trusted ingress that authenticates and authorizes the approver may
//! deliver a decision to the executor. The adapter must bind the response to
//! the pending request presented to that approver. A plugin result, event,
//! flow field, or model value is never authorization, even if it says
//! "approved". Do not expose checkpoint or command writes to untrusted authors.
//!
//! The executor accepts a decision only for the exact still-pending invocation;
//! ignore stale or duplicate decisions. Persist the accepted decision and the
//! resulting checkpoint, plus any newly authorized command, in the same
//! journal commit. Denial does not release the command. The trusted ingress
//! must not acknowledge a decision before its handling is durable.

use serde::{Deserialize, Serialize};

use crate::{channel::InvocationRef, plugin::NodeKey, types::Bindings};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityApproval {
    NotRequired,
    Required,
}

impl CapabilityApproval {
    /// Flow authors can request an extra gate, not relax registered policy.
    pub fn requires_approval(self, flow_adds_approval: bool) -> bool {
        self == Self::Required || flow_adds_approval
    }
}

/// The action shown to the approver. Retries of the same request keep this
/// identity and these inputs; a new visit to a flow node never reuses it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub invocation: InvocationRef,
    pub node: NodeKey,
    pub inputs: Bindings,
}

/// Data exchanged with trusted ingress, not a proof of authorization on its
/// own. There is deliberately no `ApprovalDecision` plugin payload variant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalDecision {
    pub invocation: InvocationRef,
    pub verdict: ApprovalVerdict,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalVerdict {
    Approved,
    Denied,
}
