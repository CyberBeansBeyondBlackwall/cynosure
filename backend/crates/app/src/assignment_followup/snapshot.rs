use chrono::{DateTime, FixedOffset, NaiveDateTime, TimeZone};
use cynosure_contract::{slot::SlotSelector, types::Value};
use cynosure_memory_store::{MemoryReader, SlotEntity, SlotFilter};
use serde::{Deserialize, Serialize};

use super::{CLOSED, EntityId, Result, Scope, record, string};

#[derive(Serialize, Deserialize)]
pub(super) struct Candidate {
    pub entity: EntityId,
    pub owner: EntityId,
    pub owner_name: String,
    pub title: String,
    pub status: String,
    pub due: String,
    pub as_of: String,
    pub overdue: bool,
    pub task_source: String,
    pub due_source: String,
    pub assignment_event: i64,
    pub task_event: i64,
    pub evidence: Option<Evidence>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Evidence {
    pub source: String,
    pub subject: String,
    pub body: String,
}

fn evidence(
    reader: &MemoryReader,
    source: &str,
    at: DateTime<FixedOffset>,
) -> Result<Option<Evidence>> {
    // These sources are the importer's allowlisted inbox records, not arbitrary
    // documents (or the evaluation labels from the source archive).
    if !source.starts_with("demo:inbox.csv:") {
        return Err("expected inbox evidence source ID".into());
    }
    #[derive(Deserialize)]
    struct Mail {
        subject: String,
        body: String,
        received: String,
    }
    let raw = reader
        .source(source)?
        .ok_or("configured inbox source does not exist")?;
    let mail: Mail = serde_json::from_str(&raw)?;
    let local = NaiveDateTime::parse_from_str(&mail.received, "%Y-%m-%d %H:%M")?;
    let received = FixedOffset::east_opt(3 * 3600)
        .unwrap()
        .from_local_datetime(&local)
        .single()
        .unwrap();
    Ok((received <= at).then(|| Evidence {
        source: source.into(),
        subject: mail.subject,
        body: mail.body,
    }))
}

// Replay the three named slots from source events. The current projection is
// not a snapshot at the scheduler occurrence, especially during catch-up.
fn as_of(
    reader: &MemoryReader,
    entity: &SlotEntity,
    at: DateTime<FixedOffset>,
) -> Result<Option<Candidate>> {
    let mut versions = std::collections::BTreeMap::new();
    let mut cursor = 0;
    loop {
        let events = reader.slot_history(&entity.id, cursor, 128)?;
        let len = events.len();
        for event in events {
            cursor = event.id;
            if DateTime::parse_from_rfc3339(&event.at)? > at {
                continue;
            }
            for delta in event.changes {
                let name = delta.name.as_str();
                if delta.entity != entity.id || !matches!(name, "assignment" | "task" | CLOSED) {
                    continue;
                }
                if let Some(version) = delta.after {
                    let id = version.event;
                    let source = if id == event.id {
                        event.source.clone()
                    } else {
                        reader
                            .slot_event(id)?
                            .ok_or("missing assignment history event")?
                            .source
                    };
                    versions.insert(name.to_owned(), (version, source));
                } else {
                    versions.remove(name);
                }
            }
        }
        if len < 128 {
            break;
        }
    }
    if versions.contains_key(CLOSED) {
        return Ok(None);
    }
    let (Some((task, task_source)), Some((assignment, due_source))) =
        (versions.get("task"), versions.get("assignment"))
    else {
        return Ok(None);
    };
    if task.slot.type_id.0 != "Task" || assignment.slot.type_id.0 != "Assignment" {
        return Ok(None);
    }
    let task_fields = record(&task.slot.value)?;
    let assignment_fields = record(&assignment.slot.value)?;
    let (Value::EntityRef(owner), Value::Time(due)) =
        (&assignment_fields["owner"], &assignment_fields["due"])
    else {
        return Err("invalid Assignment slot".into());
    };
    let owner_entity = reader
        .slot_entity(owner)?
        .ok_or("missing assignment owner")?;
    let Some(person) = owner_entity
        .slots
        .get("person")
        .filter(|p| p.slot.type_id.0 == "Person")
    else {
        return Err("missing Person slot for assignment owner".into());
    };
    Ok(Some(Candidate {
        entity: entity.id.clone(),
        owner: owner.clone(),
        owner_name: string(&record(&person.slot.value)?["name"])?.into(),
        title: string(&task_fields["title"])?.into(),
        status: string(&task_fields["status"])?.into(),
        due: due.clone(),
        as_of: at.to_rfc3339(),
        overdue: DateTime::parse_from_rfc3339(due)? < at,
        task_source: task_source.clone(),
        due_source: due_source.clone(),
        assignment_event: assignment.event,
        task_event: task.event,
        evidence: None,
    }))
}

pub(super) fn scan(reader: &MemoryReader, scope: &Scope, at: &str) -> Result<Vec<Candidate>> {
    let at = DateTime::parse_from_rfc3339(at)?;
    let filter = [SlotFilter {
        selector: SlotSelector {
            type_id: "Task".into(),
            name: Some("task".try_into()?),
        },
        value: None,
    }];
    let mut cursor = None;
    let mut candidates = vec![];
    loop {
        let ids = reader.find_slots(&filter, cursor.as_ref(), 128)?;
        if ids.is_empty() {
            break;
        }
        for id in &ids {
            let Some(entity) = reader.slot_entity(id)? else {
                continue;
            };
            if scope.only_task_source.as_ref().is_some_and(|source| {
                entity
                    .slots
                    .get("task")
                    .is_none_or(|task| &task.source != source)
            }) {
                continue;
            }
            let Some(mut candidate) = as_of(reader, &entity, at)? else {
                continue;
            };
            if let Some(source) = scope.evidence.get(&candidate.task_source) {
                candidate.evidence = evidence(reader, source, at)?;
            }
            if candidate.overdue || candidate.evidence.is_some() {
                candidates.push(candidate);
            }
        }
        cursor = ids.last().cloned();
    }
    Ok(candidates)
}
