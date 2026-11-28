//! Host-only trial of an immutable authored snapshot. This is capability
//! isolation, not an OS sandbox for arbitrary Rust adapters. Install only
//! audited, cooperative simulation code and user-authorized Think adapters.
mod report;
mod runner;
#[cfg(test)]
mod tests;

pub use report::*;
pub use runner::run;

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use cynosure_contract::{
    ContractFuture,
    approval::ApprovalRequest,
    plugin::NodeKey,
    think::{Think, ThinkRequest},
    types::{Bindings, Value},
};
use cynosure_flow_executor::checker::{CheckedFlow, Diagnostic, Registry, check_json};
use cynosure_memory_store::MemoryReader;
use sha2::{Digest, Sha256};

/// Only a trusted user-scoped loader may vouch that the bytes came from this
/// name and commit. No repo handles, ref resolution or working-tree reads here.
pub struct Snapshot {
    revision: Revision,
    document: Box<[u8]>,
}

impl Snapshot {
    pub fn from_trusted_load(
        name: String,
        commit: String,
        document: Box<[u8]>,
    ) -> Result<Self, AdmissionError> {
        if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
            return Err(AdmissionError::InvalidName);
        }
        if !matches!(commit.len(), 40 | 64)
            || !commit
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || commit.bytes().all(|b| b == b'0')
        {
            return Err(AdmissionError::InvalidCommit);
        }
        let revision = Revision {
            name,
            commit,
            document_sha256: format!("{:x}", Sha256::digest(&document)),
        };
        Ok(Self { revision, document })
    }

    /// Also lets the caller derive the exact input schema for event generation.
    /// `run` repeats this against the registry it will actually use.
    pub fn check(&self, registry: &Registry) -> Result<CheckedFlow, AdmissionError> {
        let doc = std::str::from_utf8(&self.document)
            .map_err(|_| AdmissionError::InvalidDocumentEncoding)?;
        check_json(doc, registry).map_err(AdmissionError::Check)
    }
}

#[derive(Debug)]
pub enum AdmissionError {
    InvalidName,
    InvalidCommit,
    InvalidDocumentEncoding,
    Check(Diagnostic),
    BatchLimit,
    InvalidConfiguration,
}

pub struct Case {
    pub origin: Origin,
    pub start: TrialStart,
    /// Run-scoped buffered notifications, in supplied order per plugin stream.
    pub followups: Vec<Event>,
}

pub enum TrialStart {
    Event(Event),
    Manual(Bindings),
    ScheduleTick,
}

pub struct Event {
    pub plugin: String,
    pub event: String,
    pub value: Value,
}

/// Trusted in-process stand-in for one capability. No handles to the journal,
/// memory, transport or approvals are supplied. Human waits may answer using
/// a rule here, or remain waiting; an executor approval gate is never answered.
pub type Simulation = fn(&ApprovalRequest) -> Simulated;

pub enum Simulated {
    Reply(Bindings),
    Wait,
    Failed,
}

/// Must be implemented by trusted host code, using only the given read-only
/// view for memory tools. No mutating tool registry may be captured or built.
pub trait ReadOnlyThink: Send + Sync {
    fn think(&self, memory: &MemoryReader, request: ThinkRequest) -> ContractFuture<'_, Value>;
}

pub enum ThinkMode {
    Disabled,
    /// Chat authoring previews synthesize model and ordinary plugin results.
    /// Approval gates and declared waits still stop execution in the sandbox.
    GraphPreview {
        case: usize,
    },
    Deterministic {
        id: String,
        reply: fn(ThinkRequest) -> crate::Result<Value>,
    },
    Authorized {
        id: String,
        memory: MemoryReader,
        adapter: Arc<dyn ReadOnlyThink>,
    },
}

impl Think for ThinkMode {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        match self {
            Self::Disabled => {
                Box::pin(async { Err("Think is not installed for this trial".into()) })
            }
            Self::GraphPreview { .. } => Box::pin(async move {
                #[cfg(unix)]
                if let Some(result) = crate::morning_digest::simulate_compose(&request) {
                    return result;
                }
                sample(&request.spec.response)
            }),
            Self::Deterministic { reply, .. } => Box::pin(async move { reply(request) }),
            Self::Authorized {
                memory, adapter, ..
            } => adapter.think(memory, request),
        }
    }
}

pub struct Sandbox<'a> {
    /// Existing trusted local scratch directory, never a production store path.
    pub scratch: &'a Path,
    pub simulation_id: &'a str,
    pub stubs: &'a HashMap<NodeKey, Simulation>,
    pub think: ThinkMode,
    pub limits: Limits,
}

pub struct Limits {
    pub max_steps_per_case: usize,
    pub max_events: usize,
    pub max_time: Duration,
    /// Aggregate serialized evidence (actions, prompts and terminal outputs),
    /// excluding bounded report metadata. Exhaustion stops the affected run.
    pub max_output_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_steps_per_case: 256,
            max_events: 128,
            max_time: Duration::from_secs(15),
            max_output_bytes: 256 * 1024,
        }
    }
}

/// Generate structurally valid values for the dry run without reading mail or
/// calling the model. Values are examples, never evidence of model accuracy.
pub(crate) fn sample(schema: &cynosure_contract::types::Type) -> crate::Result<Value> {
    use cynosure_contract::types::{DurationValue, EntityId, Type};
    Ok(match schema {
        Type::Text => Value::Text("Пробное значение".into()),
        Type::Number => Value::Number(0.into()),
        Type::Bool => Value::Bool(true),
        Type::Time => Value::Time("2026-01-01T00:00:00Z".into()),
        Type::Duration => Value::Duration(DurationValue {
            amount: 0.into(),
            unit: "seconds".into(),
        }),
        Type::Record(fields) => Value::Record(sample_bindings(fields)?),
        Type::Tuple(items) => Value::Tuple(items.iter().map(sample).collect::<crate::Result<_>>()?),
        Type::Sum(variants) => {
            let (variant, payload) = variants
                .first_key_value()
                .ok_or("empty sum has no sample")?;
            Value::Sum {
                variant: variant.clone(),
                payload: payload.as_ref().map(sample).transpose()?.map(Box::new),
            }
        }
        Type::List(_) => Value::List(vec![]),
        Type::Optional(_) => Value::Optional(None),
        Type::EntityRef => Value::EntityRef(EntityId(uuid::Uuid::nil().to_string())),
    })
}

pub(crate) fn sample_bindings(ports: &cynosure_contract::types::Ports) -> crate::Result<Bindings> {
    ports
        .iter()
        .map(|(name, ty)| Ok((name.clone(), sample(ty)?)))
        .collect()
}
