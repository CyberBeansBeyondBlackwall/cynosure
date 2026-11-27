use cynosure_contract::{
    approval::ApprovalRequest, channel::InvocationRef, plugin::NodeKey, types::Bindings,
};
use serde::Serialize;

pub const REPORT_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Revision {
    pub(super) name: String,
    pub(super) commit: String,
    pub(super) document_sha256: String,
}

impl Revision {
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn commit(&self) -> &str {
        &self.commit
    }
    pub fn document_sha256(&self) -> &str {
        &self.document_sha256
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Replay,
    Synthetic,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "adapter", rename_all = "snake_case")]
pub enum ThinkSource {
    Disabled,
    DeterministicStub(String),
    AuthorizedReadOnly(String),
}

/// Evidence from a simulation, never proof of approval, enablement or delivery.
/// Treat bindings as user-private; examples can include the original input.
#[derive(Debug, Serialize)]
pub struct TrialReport {
    pub version: u32,
    pub revision: Revision,
    pub think: ThinkSource,
    pub simulation: String,
    pub runs: Vec<RunReport>,
}

#[derive(Debug, Serialize)]
pub struct RunReport {
    /// Zero-based index into the supplied batch, including rejected cases.
    pub index: usize,
    pub origin: Origin,
    pub started: bool,
    pub steps: usize,
    pub outcome: Outcome,
    pub proposed_actions: Vec<Invocation>,
    pub prompts: Vec<Prompt>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", content = "request", rename_all = "snake_case")]
pub enum Prompt {
    Approval(Invocation),
    HumanReply(Invocation),
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Outcome {
    Completed { outputs: Bindings },
    Waiting { reason: Wait },
    Incomplete { reason: Limit },
    Rejected { reason: InputError },
    Failed { reason: Failure },
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Wait {
    Approval,
    HumanReply,
    ExternalPlugin { node: NodeKey },
    Event { plugin: String, event: String },
    Timer { delay_ms: i64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Limit {
    Steps,
    Time,
    Output,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InputError {
    WrongTrigger,
    InvalidStartBindings,
    InvalidEvent { followup: Option<usize> },
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Failure {
    Journal,
    Start,
    Execution,
    Think,
    MissingSimulation { node: NodeKey },
    InvalidSimulationOutput { node: NodeKey },
    SimulatedPluginError { node: NodeKey },
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub started: usize,
    pub completed: usize,
    pub waiting: usize,
    pub incomplete: usize,
    pub rejected: usize,
    pub failed: usize,
    pub proposed_actions: usize,
    pub approval_prompts: usize,
    pub human_prompts: usize,
}

impl TrialReport {
    pub fn summary(&self) -> Summary {
        let mut s = Summary::default();
        for run in &self.runs {
            s.started += usize::from(run.started);
            match run.outcome {
                Outcome::Completed { .. } => s.completed += 1,
                Outcome::Waiting { .. } => s.waiting += 1,
                Outcome::Incomplete { .. } => s.incomplete += 1,
                Outcome::Rejected { .. } => s.rejected += 1,
                Outcome::Failed { .. } => s.failed += 1,
            }
            s.proposed_actions += run.proposed_actions.len();
            for prompt in &run.prompts {
                match prompt {
                    Prompt::Approval(_) => s.approval_prompts += 1,
                    Prompt::HumanReply(_) => s.human_prompts += 1,
                }
            }
        }
        s
    }
}

/// Inputs as attempted in the simulation, not a frozen production effect or
/// an approval request that can be passed to the live decision service.
#[derive(Debug, Serialize)]
pub struct Invocation {
    pub invocation: InvocationRef,
    pub node: NodeKey,
    pub inputs: Bindings,
}

impl From<&ApprovalRequest> for Invocation {
    fn from(request: &ApprovalRequest) -> Self {
        Self {
            invocation: request.invocation.clone(),
            node: request.node.clone(),
            inputs: request.inputs.clone(),
        }
    }
}
impl From<ApprovalRequest> for Invocation {
    fn from(request: ApprovalRequest) -> Self {
        Self {
            invocation: request.invocation,
            node: request.node,
            inputs: request.inputs,
        }
    }
}
