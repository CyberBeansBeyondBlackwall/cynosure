//! Opt-in, local assignment review. Only a browser decision can authorize a write.
mod flow;
mod judgment;
mod revision;
mod snapshot;

use std::{collections::BTreeMap, sync::Arc};

use chrono::DateTime;
use cynosure_contract::{
    ContractFuture,
    channel::InvocationRef,
    flow::{Flow, Node, Trigger},
    plugin::NodeKey,
    slot::{Slot, SlotChange, SlotWrite, SlotWriter},
    think::{Think, ThinkRequest},
    types::{Bindings, EntityId, Value},
};
use cynosure_flow_executor::{Start, Status};
use cynosure_memory_store::MemoryStore;
use serde::{Deserialize, Serialize};

use crate::{Result, UserHost, UserStorage, api::MessageDraft, scheduler, web_ask};
use snapshot::Candidate;

const EVENT: &str = "assignment_followup";
const REMINDER: &str = "assignment_reminder";
const CLOSED: &str = "assignment_closed";

/// Trusted provisioning, not model-produced associations. Only explicitly
/// linked inbox records are reviewed; the schedule itself is configured separately.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    /// Optional restriction by Task source ID; omitted means all assignments.
    pub only_task_source: Option<String>,
    /// Task source ID -> related inbox source ID.
    #[serde(default)]
    pub evidence: BTreeMap<String, String>,
}

/// Install the scheduler binding but do not create any recurring work.
pub fn open(
    storage: UserStorage,
    zone: &str,
    scope: Scope,
    judgment: Arc<dyn Think>,
) -> Result<Arc<UserHost>> {
    let storage = storage.with_scheduler(scheduler::Config::new(
        zone,
        [(EVENT.into(), Some(flow::followup()))].into(),
    )?);
    let memory = storage.open_memory()?;
    UserHost::open(
        &storage,
        Arc::new(Followup {
            memory,
            scope,
            judgment,
        }),
        |_| Ok(()),
    )
}

/// Explicit user-supplied cadence; returns an ordinary scheduler run.
pub async fn create_schedule(
    host: &UserHost,
    expression: String,
) -> Result<cynosure_contract::channel::RunId> {
    let run =
        cynosure_contract::channel::RunId(format!("followup-schedule:{}", uuid::Uuid::new_v4()));
    let flow = Flow {
        trigger: Trigger::Manual,
        entry: "create".into(),
        nodes: [(
            "create".into(),
            Node::Plugin {
                node: NodeKey {
                    plugin: "scheduler".into(),
                    name: "create".into(),
                },
                add_approval: false,
                overrides: vec![],
            },
        )]
        .into(),
        control_edges: Default::default(),
        data_edges: vec![],
    };
    let status = host
        .start(
            run.clone(),
            flow,
            Start::Manual(
                [
                    ("event".into(), text(EVENT)),
                    ("expression".into(), text(expression)),
                ]
                .into(),
            ),
        )
        .await?;
    if matches!(status, Status::Failed { .. }) {
        return Err("could not start schedule creation".into());
    }
    Ok(run)
}

struct Followup {
    memory: Arc<MemoryStore>,
    scope: Scope,
    judgment: Arc<dyn Think>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Change {
    Due(String),
    Close,
}

impl Change {
    fn parse_comment(decision: &Value) -> Option<Self> {
        let body = comment(decision)?;
        if body == "close" {
            return Some(Self::Close);
        }
        let due = body.strip_prefix("due ")?;
        let new = DateTime::parse_from_rfc3339(due).ok()?;
        Some(Self::Due(new.to_rfc3339()))
    }

    fn from_comment(decision: &Value, old: &str) -> Option<Self> {
        match Self::parse_comment(decision)? {
            Self::Due(new)
                if DateTime::parse_from_rfc3339(&new).ok()?
                    == DateTime::parse_from_rfc3339(old).ok()? =>
            {
                None
            }
            change => Some(change),
        }
    }
}

fn comment(decision: &Value) -> Option<&str> {
    match decision {
        Value::Sum {
            variant,
            payload: Some(body),
        } if variant == "comment" => string(body).ok(),
        _ => None,
    }
}

fn approved(v: &Value) -> bool {
    matches!(v, Value::Sum { variant, payload: None } if variant == "approve")
}

fn text(v: impl Into<String>) -> Value {
    Value::Text(v.into())
}
fn encoded(v: impl Serialize) -> Result<Value> {
    Ok(text(serde_json::to_string(&v)?))
}
fn string(v: &Value) -> Result<&str> {
    match v {
        Value::Text(s) => Ok(s),
        _ => Err("expected text".into()),
    }
}
fn record(v: &Value) -> Result<&Bindings> {
    match v {
        Value::Record(r) => Ok(r),
        _ => Err("expected record".into()),
    }
}

impl Followup {
    async fn review(
        &self,
        candidate: &Candidate,
        invocation: InvocationRef,
    ) -> Result<Option<MessageDraft>> {
        let evidence = match &candidate.evidence {
            Some(e) => judgment::review(self.judgment.as_ref(), invocation, candidate, e).await?,
            None => judgment::Outcome::None,
        };
        if !candidate.overdue && !evidence.unclarified() {
            return Ok(None);
        }
        let status = if candidate.overdue {
            "просрочено"
        } else {
            "не просрочено"
        };
        Ok(Some(MessageDraft {
            recipient: candidate.owner_name.clone(),
            text: format!(
                "{}, добрый день! Пожалуйста, сообщите статус поручения «{}» и подтвердите срок.\n\nНа {}: {}. Срок в поручении: {}. Статус из импорта: {}. Источник: {}.{}\n\nОдобрение записывает напоминание в историю; письмо не отправляется. Для изменения срока оставьте комментарий `due <RFC3339>`, для закрытия — `close`. Оба действия требуют отдельного подтверждения.",
                candidate.owner_name,
                candidate.title,
                candidate.as_of,
                status,
                candidate.due,
                candidate.status,
                candidate.task_source,
                evidence.note(),
            ),
        }))
    }

    async fn commit(&self, inv: InvocationRef, c: &Candidate, action: Action) -> Result<Value> {
        let reader = self.memory.reader();
        let current = reader
            .slot_entity(&c.entity)?
            .ok_or("assignment no longer exists")?;
        // If killed after the writer commits but before the executor checkpoints,
        // the invocation already appears in history: do not reinterpret the reply.
        let mut after = 0;
        loop {
            let events = reader.slot_history(&c.entity, after, 128)?;
            if events.iter().any(|e| e.invocation.as_ref() == Some(&inv)) {
                return Ok(text("recorded"));
            }
            if events.len() < 128 {
                break;
            }
            after = events.last().unwrap().id;
        }
        if current.id != c.entity
            || current.slots.contains_key(CLOSED)
            || current.slots.get("assignment").map(|s| s.event) != Some(c.assignment_event)
            || current.slots.get("task").map(|s| s.event) != Some(c.task_event)
        {
            return Ok(text("stale: no effect"));
        }
        let (name, type_id, value) = match &action {
            Action::Reminder(draft) => (REMINDER, "Text", text(draft)),
            Action::Change(Change::Close) => {
                (CLOSED, "Text", text("Closed by explicit web.ask approval"))
            }
            Action::Change(Change::Due(due)) => (
                "assignment",
                "Assignment",
                Value::Record(
                    [
                        ("owner".into(), Value::EntityRef(c.owner.clone())),
                        ("due".into(), Value::Time(due.clone())),
                    ]
                    .into(),
                ),
            ),
        };
        let source = format!(
            "assignment-followup:approval:{}:{}",
            inv.run.0, inv.invocation.0
        );
        self.memory.put_source(
            &source,
            &serde_json::to_string_pretty(&serde_json::json!({
                "decision": "web.ask:approve", "action": action, "scheduled_at": c.as_of,
                "task_source": c.task_source, "deadline_source": c.due_source,
                "previous_due": c.due, "evidence_source": c.evidence.as_ref().map(|e| &e.source),
            }))?,
        )?;
        self.memory
            .slot_writer()?
            .write(
                inv,
                SlotWrite {
                    source,
                    change: SlotChange::Set {
                        entity: c.entity.clone(),
                        name: name.try_into()?,
                        slot: Slot {
                            type_id: type_id.into(),
                            value,
                        },
                    },
                },
            )
            .await?;
        Ok(text("recorded"))
    }
}

#[derive(Serialize)]
enum Action {
    Reminder(String),
    Change(Change),
}

impl Think for Followup {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        if request.invocation.run.0.starts_with("chat-reply/")
            && request.invocation.invocation.0 == "answer"
        {
            return self.judgment.think(request);
        }
        Box::pin(async move { flow::evaluate(self, request).await })
    }
}

#[cfg(test)]
mod tests;
