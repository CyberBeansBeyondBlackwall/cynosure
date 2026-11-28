use std::collections::BTreeMap;

use cynosure_contract::{
    approval::{ApprovalDecision, ApprovalRequest},
    channel::{InvocationId, InvocationRef, RunId},
    flow::{ControlRoute, NodeId},
    slot::SlotName,
    types::Bindings,
};
use serde::{Deserialize, Serialize};

use crate::{ApprovalResult, Error, Result, Status, plan::Plan};

#[derive(Deserialize, Serialize)]
pub(crate) struct State {
    pub plan: Plan,
    pub phase: Phase,
    activation: u64,
    // Runs take one control route at a time. Each entry is the most recent
    // successful output of that node on this run's single execution path.
    outputs: BTreeMap<NodeId, Bindings>,
    pub decisions: Vec<ApprovalDecision>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approval_results: Vec<ApprovalResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released_approval_at_ms: Option<i64>,
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Phase {
    Active {
        node: NodeId,
        inputs: Bindings,
        wait: Wait,
    },
    Completed(Bindings),
    Denied,
    Failed(String),
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Wait {
    Ready,
    Event {
        plugin: String,
        event: String,
    },
    Timer {
        deadline_ms: i64,
    },
    Reply(ApprovalRequest),
    Approval(ApprovalRequest),
    SlotApproval {
        request: ApprovalRequest,
        names: Vec<SlotName>,
    },
    ApprovalGrace {
        request: ApprovalRequest,
        names: Vec<SlotName>,
        due_ms: i64,
        approved: bool,
    },
}

impl Wait {
    pub fn pending_approval(&self) -> Option<(&ApprovalRequest, &[SlotName])> {
        match self {
            Self::Approval(request) => Some((request, &[])),
            Self::SlotApproval { request, names } => Some((request, names)),
            _ => None,
        }
    }

    pub fn approval(request: ApprovalRequest, names: Vec<SlotName>) -> Self {
        if names.is_empty() {
            Self::Approval(request)
        } else {
            Self::SlotApproval { request, names }
        }
    }
}

impl State {
    pub fn new(plan: Plan, node: NodeId, inputs: Bindings) -> Self {
        Self {
            plan,
            phase: Phase::Active {
                node,
                inputs,
                wait: Wait::Ready,
            },
            activation: 1,
            outputs: BTreeMap::new(),
            decisions: vec![],
            approval_results: vec![],
            released_approval_at_ms: None,
        }
    }

    pub fn invocation(&self, run: &RunId) -> InvocationRef {
        InvocationRef {
            run: run.clone(),
            invocation: InvocationId(self.activation.to_string()),
        }
    }

    pub fn set_wait(&mut self, next: Wait) {
        let Phase::Active { wait, .. } = &mut self.phase else {
            unreachable!("only an active node can wait")
        };
        *wait = next;
    }

    pub fn next_activation(&mut self) -> Result<()> {
        self.activation = self
            .activation
            .checked_add(1)
            .ok_or(Error::Invariant("activation counter exhausted"))?;
        Ok(())
    }

    pub fn fail(&mut self, reason: String) {
        self.phase = Phase::Failed(reason);
    }

    pub fn complete(&mut self, route: ControlRoute, outputs: Bindings) -> Result<()> {
        let Phase::Active { node, .. } = &self.phase else {
            return Err(Error::Invariant("only an active node can complete"));
        };
        let Some((id, edge)) = self
            .plan
            .flow
            .control_edges
            .iter()
            .find(|(_, edge)| &edge.from == node && edge.route == route)
        else {
            self.phase = Phase::Completed(outputs);
            return Ok(());
        };
        self.outputs.insert(node.clone(), outputs);
        let mut inputs = Bindings::new();
        for data in
            self.plan.flow.data_edges.iter().filter(|data| {
                data.to.node == edge.to && data.on.as_ref().is_none_or(|on| on == id)
            })
        {
            let value = self
                .outputs
                .get(&data.from.node)
                .and_then(|bindings| bindings.get(&data.from.port))
                .ok_or(Error::Invariant("validated edge has no output"))?;
            inputs.insert(data.to.port.clone(), value.clone());
        }
        let to = edge.to.clone();
        self.next_activation()?;
        self.phase = Phase::Active {
            node: to,
            inputs,
            wait: Wait::Ready,
        };
        Ok(())
    }

    pub fn status(&self) -> Status {
        match &self.phase {
            Phase::Active { node, wait, .. } => match wait {
                Wait::Ready => Status::Ready { node: node.clone() },
                Wait::Event { plugin, event } => Status::AwaitingEvent {
                    plugin: plugin.clone(),
                    event: event.clone(),
                },
                Wait::Timer { deadline_ms } => Status::AwaitingTimer {
                    deadline_ms: *deadline_ms,
                },
                Wait::Reply(request) => Status::AwaitingReply {
                    request: request.clone(),
                },
                Wait::Approval(request) | Wait::SlotApproval { request, .. } => {
                    Status::AwaitingApproval(request.clone())
                }
                Wait::ApprovalGrace {
                    request,
                    due_ms,
                    approved,
                    ..
                } => Status::ApprovalGrace {
                    request: request.clone(),
                    due_ms: *due_ms,
                    approved: *approved,
                },
            },
            Phase::Completed(outputs) => Status::Completed {
                outputs: outputs.clone(),
            },
            Phase::Denied => Status::Denied,
            Phase::Failed(message) => Status::Failed {
                message: message.clone(),
            },
        }
    }
}
