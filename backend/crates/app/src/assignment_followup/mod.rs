//! Opt-in, local assignment review. Automatic effects only record local reminders.
mod automatic;
pub(crate) use automatic::flush as flush_automation;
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

pub(crate) const EVENT: &str = "assignment_followup";
pub(crate) const REMINDER_ASK: &str = "assignment_reminder_ask";

pub(crate) fn reminder_ask_registration() -> cynosure_contract::plugin::NodeRegistration {
    let mut node = web_ask::registration();
    node.key.name = REMINDER_ASK.into();
    node.inputs.insert(
        "automation_case".into(),
        cynosure_contract::types::Type::Text,
    );
    node.inputs
        .insert("offer_after".into(), cynosure_contract::types::Type::Text);
    node
}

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
    open_with_digest(storage, zone, scope, judgment, false)
}

/// Optionally bind the ordinary morning digest alongside assignment review.
/// Neither schedule is created here.
pub fn open_with_digest(
    storage: UserStorage,
    zone: &str,
    scope: Scope,
    judgment: Arc<dyn Think>,
    digest: bool,
) -> Result<Arc<UserHost>> {
    let mut bindings = BTreeMap::from([(EVENT.into(), Some(flow::followup()))]);
    if digest {
        bindings.insert(
            crate::morning_digest::EVENT.into(),
            Some(crate::morning_digest::flow()),
        );
    }
    bindings.insert(crate::todo::MONDAY.into(), None);
    let mut storage = storage.with_scheduler(scheduler::Config::new(zone, bindings)?);
    storage.todo_waiting = scope.only_task_source.is_some().then(|| scope.clone());
    let memory = storage.open_memory()?;
    UserHost::open(
        &storage,
        Arc::new(Followup {
            memory,
            automation: crate::chat::ChatStore::open(&storage.path)?,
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
    create_event_schedule(host, EVENT, expression).await
}

/// Explicit user-supplied cadence for the separately opted-in digest.
pub async fn create_digest_schedule(
    host: &UserHost,
    expression: String,
) -> Result<cynosure_contract::channel::RunId> {
    create_event_schedule(host, crate::morning_digest::EVENT, expression).await
}

pub(crate) async fn create_event_schedule(
    host: &UserHost,
    event: &str,
    expression: String,
) -> Result<cynosure_contract::channel::RunId> {
    let run =
        cynosure_contract::channel::RunId(format!("schedule:{event}:{}", uuid::Uuid::new_v4()));
    let status = host
        .start(
            run.clone(),
            create_schedule_flow(),
            Start::Manual(
                [
                    ("event".into(), text(event)),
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

pub(crate) fn create_schedule_flow() -> Flow {
    Flow {
        title: None,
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
        titles: Default::default(),
    }
}

pub(crate) fn deadline_count(host: &UserHost, at: &str) -> Result<usize> {
    Ok(
        snapshot::scan(&host.memory.reader(), &Scope::default(), at)?
            .into_iter()
            .filter(|assignment| assignment.overdue)
            .count(),
    )
}

struct Followup {
    memory: Arc<MemoryStore>,
    automation: crate::chat::ChatStore,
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
    ) -> Result<Option<(MessageDraft, bool)>> {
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
        Ok(Some((
            MessageDraft {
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
            },
            evidence.is_discrepancy(),
        )))
    }

    async fn commit(&self, inv: InvocationRef, c: &Candidate, action: Action) -> Result<Value> {
        self.commit_with_rule(inv, c, action, None).await
    }

    async fn commit_with_rule(
        &self,
        inv: InvocationRef,
        c: &Candidate,
        action: Action,
        rule: Option<&crate::morning_digest::RuleProvenance>,
    ) -> Result<Value> {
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
            "assignment-followup:{}:{}:{}",
            if rule.is_some() {
                "automation"
            } else {
                "approval"
            },
            inv.run.0,
            inv.invocation.0
        );
        self.memory.put_source(
            &source,
            &serde_json::to_string_pretty(&serde_json::json!({
                "decision": if rule.is_some() { "automation:local" } else { "web.ask:approve" },
                "rule": rule, "action": action, "scheduled_at": c.as_of,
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
    fn chat(
        &self,
        request: ThinkRequest,
    ) -> ContractFuture<'_, cynosure_contract::think::ChatAnswer> {
        self.judgment.chat(request)
    }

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

pub(crate) fn waiting_rows(
    host: &UserHost,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<crate::todo::TodoRow>> {
    use crate::todo::{TodoContent, TodoRow, TodoStatus};
    let Some(scope) = &host.todo_waiting else {
        return Ok(vec![]);
    };
    let at = now.with_timezone(&chrono_tz::Europe::Moscow).to_rfc3339();
    let rows = snapshot::scan(&host.memory.reader(), scope, &at)?;
    Ok(rows
        .into_iter()
        .map(|row| TodoRow {
            id: format!("assignment:{}", row.entity.0),
            source: row.task_source,
            why: format!("Поручено: {}", row.owner_name),
            content: TodoContent::Action {
                title: row.title,
                entity: Some(row.entity.0),
            },
            status: TodoStatus::Open,
            carried: None,
        })
        .collect())
}
