use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

use cynosure_contract::{
    think::ThinkUsage,
    types::{EntityId, Value},
};
use serde::Serialize;
use serde_json::Value as Json;

use crate::{MemoryTool, ThinkError};

#[derive(Default)]
pub struct ObservedOptions {
    /// Trusted host lookup, bound to the same user as the reader and to the
    /// inbound message's visibility cutoff. It must not mutate application state.
    pub find_open_mail_decisions: Option<Arc<FindOpenMailDecisions>>,
    /// Advertise the read-only `history` tool (an entity's change events).
    pub history: bool,
}

pub type FindOpenMailDecisions = dyn Fn(MailDecisionQuery) -> MailDecisionFuture + Send + Sync;
pub type MailDecisionFuture =
    Pin<Box<dyn Future<Output = Result<MailDecisionPage, ThinkError>> + Send>>;

pub struct MailDecisionQuery {
    pub query: String,
    pub cursor: Option<String>,
    pub limit: u32,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct MailDecisionPage {
    pub decisions: Vec<OpenMailDecision>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<OpenMailTask>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct OpenMailDecision {
    /// Exact outstanding authority as an opaque host reference, not a label.
    pub authority_ref: String,
    pub question: String,
    /// RFC 3339 timestamp of the current question.
    pub question_at: String,
    pub prior_messages: Vec<PriorMailEvidence>,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct OpenMailTask {
    pub task_ref: String,
    pub kind: String,
    pub reason: String,
    pub prior_message: PriorMailEvidence,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct PriorMailEvidence {
    pub entity_id: EntityId,
    pub source_id: String,
    /// RFC 3339 message timestamp.
    pub received_at: String,
    pub excerpt: String,
}

/// The host may provide corrective feedback for a repairable typed answer.
/// Identity/authority violations must not supply feedback.
pub struct FinalRejection {
    pub code: &'static str,
    pub feedback: Option<std::borrow::Cow<'static, str>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResearchStage {
    #[default]
    Preflight,
    ModelTurn,
    ModelRequest,
    ModelTransport,
    ModelEnvelope,
    ModelDecode,
    ToolBatch,
    ToolExecution,
    FinalSchema,
    HostValidation,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ObservedIssue {
    pub step: u32,
    pub stage: ResearchStage,
    pub code: &'static str,
    pub http_status: Option<u16>,
    pub retried: bool,
}

pub struct ObservedResult {
    pub result: Result<Value, ThinkError>,
    /// Successful reads, ordered by model turn and call position. Private data;
    /// do not log this as telemetry. These are observations, not write permission.
    pub evidence: Vec<ToolEvidence>,
    pub turns: Vec<TurnMetrics>,
    pub issues: Vec<ObservedIssue>,
    pub tool_calls: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TurnMetrics {
    pub step: u32,
    /// None means unavailable, not zero tokens.
    pub usage: Option<ThinkUsage>,
    /// Wall time of the model step, including transport and decoding but not tool execution.
    pub wall_time: Duration,
}

pub struct ToolEvidence {
    pub step: u32,
    pub call: u32,
    pub data: Evidence,
}

pub enum Evidence {
    /// Identifiers from known result fields, not arbitrary text or call arguments.
    Memory {
        entities: Vec<EntityId>,
        sources: Vec<String>,
    },
    OpenMailDecisions(MailDecisionPage),
}

impl Evidence {
    pub(crate) fn memory(tool: &MemoryTool, result: &Json) -> Self {
        let mut entities = Vec::new();
        let mut sources = Vec::new();
        let mut entity = |id: &Json| {
            if let Some(id) = id.as_str() {
                entities.push(EntityId(id.to_owned()));
            }
        };
        let mut source = |id: &Json| {
            if let Some(id) = id.as_str() {
                sources.push(id.to_owned());
            }
        };
        let rows = result.as_array().into_iter().flatten();
        match tool {
            MemoryTool::FindEntities { .. } => rows.for_each(entity),
            MemoryTool::ReadEntity { .. } => {
                entity(&result["id"]);
                if let Some(slots) = result["slots"].as_object() {
                    for slot in slots.values() {
                        source(&slot["source"]);
                    }
                }
            }
            MemoryTool::Links { .. } | MemoryTool::Backlinks { .. } => {
                for row in rows {
                    entity(&row["from"]);
                    entity(&row["target"]);
                }
            }
            MemoryTool::SearchText { .. } => {
                for row in rows {
                    match row["kind"].as_str() {
                        Some("source") => source(&row["id"]),
                        Some("slot") => {
                            entity(&row["entity"]);
                            source(&row["source"]);
                        }
                        _ => {}
                    }
                }
            }
            // A successful non-null lookup confirms exactly the requested source.
            MemoryTool::ReadSource { id } if !result.is_null() => sources.push(id.clone()),
            // Pending tags are not actionable entity evidence.
            MemoryTool::ListTags { .. } => {
                for row in rows.filter(|row| row["approved"].as_bool() == Some(true)) {
                    entity(&row["id"]);
                }
            }
            _ => {}
        }
        Self::Memory { entities, sources }
    }
}
