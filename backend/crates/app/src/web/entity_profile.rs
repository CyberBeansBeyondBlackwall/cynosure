//! A source-backed display projection, independent of chat and memory debug DTOs.
use std::collections::{BTreeMap, BTreeSet};

use axum::{
    Json, Router,
    extract::{Query, rejection::QueryRejection},
    routing::get,
};
use cynosure_base_types::ComponentCatalog;
use cynosure_contract::{
    slot::SlotSelector,
    types::{ComponentDescription, EntityId, Type, Value},
};
use cynosure_memory_store::{MemoryReader, SlotEntity, SlotEntry, SlotFieldFilter};
use serde::Deserialize;

use super::{SelectedUser, WebError, WebResult, blocking};
use crate::api::{
    EntityProfile, ProfileContext, ProfileField, ProfileIdentity, ProfileKind, ProfileLine,
    ProfileRelated, ProfileRelatedKind, ProfileRow, ProfileTranscriptSegment,
};

const LINK_BUDGET: u32 = 200;
const FACT_LIMIT: usize = 12;
const LINE_LIMIT: usize = 240;
pub(crate) const MEETING: &str = "ProfileMeeting";
pub(crate) const MEETING_TRANSCRIPT: &str = "MeetingTranscript";
const MAILBOX: &str = "ProfileMailbox";
const ATTENDEE: &str = "ProfileAttendee";
const SENDER: &str = "ProfileSender";
const DETAIL: &str = "ProfileDetail";
const NOTE: &str = "ProfileAgentNote";
const FACT: &str = "ProfileFact";
const LINK: &str = "ProfileLink";
const MAIL: &str = "ProfileMail";
const REQUEST: &str = "ProfileRequest";

pub(crate) fn register_components(catalog: &mut ComponentCatalog) -> crate::Result<()> {
    for (name, fields) in [
        (
            MEETING,
            &[
                ("title", Type::Text),
                ("start", Type::Time),
                ("end", Type::Time),
                ("about", Type::Text),
            ][..],
        ),
        (MAILBOX, &[("email", Type::Text)][..]),
        (ATTENDEE, &[("target", Type::EntityRef)][..]),
        (
            SENDER,
            &[("target", Type::EntityRef), ("evidence", Type::Text)][..],
        ),
        (
            DETAIL,
            &[("agenda", Type::Text), ("context", Type::Text)][..],
        ),
        (NOTE, &[("next_step", Type::Text)][..]),
        (FACT, &[("text", Type::Text)][..]),
        (LINK, &[("target", Type::EntityRef)][..]),
        (
            MAIL,
            &[
                ("title", Type::Text),
                ("status", Type::Text),
                ("waiting", Type::Text),
            ][..],
        ),
        (
            REQUEST,
            &[
                ("title", Type::Text),
                ("status", Type::Text),
                ("waiting", Type::Text),
            ][..],
        ),
    ] {
        catalog.register(ComponentDescription {
            name: name.into(),
            fields: fields
                .iter()
                .map(|(key, ty)| ((*key).into(), ty.clone()))
                .collect(),
        })?;
    }
    catalog.register(ComponentDescription {
        name: MEETING_TRANSCRIPT.into(),
        fields: [(
            "segments".into(),
            Type::List(Box::new(Type::Record(
                ["offset", "text", "source"]
                    .map(|key| (key.into(), Type::Text))
                    .into(),
            ))),
        )]
        .into(),
    })?;
    Ok(())
}

pub(super) fn routes() -> Router {
    Router::new()
        .route("/entity-profile", get(get_profile))
        .route("/entity-profile/meeting", get(resolve_meeting))
        .route("/entity-profile/sender", get(resolve_sender))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileQuery {
    id: String,
    #[serde(default)]
    context: ProfileContext,
    #[serde(default)]
    focus: String,
}

async fn get_profile(
    SelectedUser(user): SelectedUser,
    query: Result<Query<ProfileQuery>, QueryRejection>,
) -> WebResult<Json<EntityProfile>> {
    let Query(query) = query?;
    let id = uuid::Uuid::parse_str(&query.id).map_err(|_| WebError::bad_request())?;
    let mut focus = Vec::new();
    if !query.focus.is_empty() {
        for field in query.focus.split(',') {
            let field = match field {
                "about" => ProfileField::About,
                "status" => ProfileField::Status,
                "due" => ProfileField::Due,
                "agenda" => ProfileField::Agenda,
                "context" => ProfileField::Context,
                _ => return Err(WebError::bad_request()),
            };
            if focus.len() == 3 || focus.contains(&field) {
                return Err(WebError::bad_request());
            }
            focus.push(field);
        }
    }
    blocking(move || {
        let reader = user.host.memory.reader();
        let id = EntityId(id.to_string());
        read(&reader, &id, query.context, &focus)?
            .map(Json)
            .ok_or_else(WebError::missing)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MeetingQuery {
    title: String,
    start: String,
    end: String,
}

/// Compatibility adapter for persisted chat entries without UUIDs. The full
/// tuple must match one trusted import; ambiguous or missing entries stay unlinked.
async fn resolve_meeting(
    SelectedUser(user): SelectedUser,
    query: Result<Query<MeetingQuery>, QueryRejection>,
) -> WebResult<Json<ProfileIdentity>> {
    let Query(query) = query?;
    let start =
        chrono::DateTime::parse_from_rfc3339(&query.start).map_err(|_| WebError::bad_request())?;
    let end =
        chrono::DateTime::parse_from_rfc3339(&query.end).map_err(|_| WebError::bad_request())?;
    if start >= end || query.title.trim().is_empty() {
        return Err(WebError::bad_request());
    }
    blocking(move || {
        let reader = user.host.memory.reader();
        let mut after = None;
        let mut found = None;
        loop {
            let ids = filtered(
                &reader,
                MEETING,
                "title",
                query.title.clone(),
                after.as_ref(),
                100,
            )
            .map_err(WebError::internal)?;
            for id in &ids {
                let Some(entity) = reader.slot_entity(id).map_err(WebError::internal)? else {
                    continue;
                };
                let Some(slot) = unique_slot(&entity, MEETING) else {
                    continue;
                };
                let time = |key| {
                    line(slot, key).and_then(|v| chrono::DateTime::parse_from_rfc3339(&v.text).ok())
                };
                if time("start") == Some(start) && time("end") == Some(end) {
                    if found.is_some() {
                        return Err(WebError::missing());
                    }
                    found = Some(ProfileIdentity { id: id.0.clone() });
                }
            }
            if ids.len() < 100 {
                break;
            }
            after = ids.into_iter().last();
        }
        found.map(Json).ok_or_else(WebError::missing)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SenderQuery {
    source: String,
}

async fn resolve_sender(
    SelectedUser(user): SelectedUser,
    query: Result<Query<SenderQuery>, QueryRejection>,
) -> WebResult<Json<ProfileIdentity>> {
    let Query(query) = query?;
    blocking(move || {
        sender(&user.host.memory.reader(), &query.source)
            .map_err(WebError::internal)?
            .map(|id| Json(ProfileIdentity { id: id.0 }))
            .ok_or_else(WebError::missing)
    })
    .await
}

pub(crate) fn sender(reader: &MemoryReader, source: &str) -> crate::Result<Option<EntityId>> {
    let ids = filtered(reader, SENDER, "evidence", source.into(), None, 2)?;
    let [id] = ids.as_slice() else {
        return Ok(None);
    };
    let Some(entity) = reader.slot_entity(id)? else {
        return Ok(None);
    };
    let target = unique_slot(&entity, SENDER)
        .filter(|entry| entry.source == source)
        .and_then(|entry| reference(entry, "target"));
    let Some(target) = target else {
        return Ok(None);
    };
    Ok(reader
        .slot_entity(&target)?
        .filter(|entity| unique_slot(entity, MAILBOX).is_some())
        .map(|entity| entity.id))
}

pub(crate) fn person_by_mailbox(
    reader: &MemoryReader,
    address: &str,
) -> crate::Result<Option<EntityId>> {
    let Some(email) = crate::demo_import::normalize_mailbox(address) else {
        return Ok(None);
    };
    let ids = filtered(reader, MAILBOX, "email", email, None, 2)?;
    let [id] = ids.as_slice() else {
        return Ok(None);
    };
    Ok(Some(id.clone()))
}

fn filtered(
    reader: &MemoryReader,
    kind: &str,
    field: &str,
    text: String,
    after: Option<&EntityId>,
    limit: u32,
) -> cynosure_memory_store::Result<Vec<EntityId>> {
    reader.find_slots_with_fields(
        &[],
        &[SlotFieldFilter {
            selector: SlotSelector {
                name: None,
                type_id: kind.into(),
            },
            fields: [(field.into(), Value::Text(text))].into(),
        }],
        after,
        limit,
    )
}

fn reference(entry: &SlotEntry, key: &str) -> Option<EntityId> {
    let Value::Record(fields) = &entry.slot.value else {
        return None;
    };
    match fields.get(key)? {
        Value::EntityRef(id) => Some(id.clone()),
        _ => None,
    }
}

fn line(entry: &SlotEntry, field: &str) -> Option<ProfileLine> {
    let Value::Record(fields) = &entry.slot.value else {
        return None;
    };
    display_line(entry, fields.get(field)?)
}

fn text_slot(entity: &SlotEntity, name: &str) -> Option<ProfileLine> {
    let entry = entity.slots.get(name)?;
    (entry.slot.type_id.0 == "Text").then_some(())?;
    display_line(entry, &entry.slot.value)
}

fn display_line(entry: &SlotEntry, value: &Value) -> Option<ProfileLine> {
    let text = match value {
        Value::Text(text) | Value::Time(text) => text.trim(),
        _ => return None,
    };
    if text.is_empty() || text.lines().count() > 1 || text.chars().count() > LINE_LIMIT {
        return None;
    }
    Some(ProfileLine {
        text: text.into(),
        source: entry.source.clone(),
    })
}

fn unique_slot<'a>(entity: &'a SlotEntity, type_id: &str) -> Option<&'a SlotEntry> {
    let mut slots = entity
        .slots
        .values()
        .filter(|entry| entry.slot.type_id.0 == type_id);
    let entry = slots.next()?;
    slots.next().is_none().then_some(entry)
}

fn transcript(entry: &SlotEntry) -> Option<Vec<ProfileTranscriptSegment>> {
    let Value::Record(fields) = &entry.slot.value else {
        return None;
    };
    let Value::List(segments) = fields.get("segments")? else {
        return None;
    };
    segments
        .iter()
        .map(|segment| {
            let Value::Record(fields) = segment else {
                return None;
            };
            let text = |field| match fields.get(field)? {
                Value::Text(value) => Some(value.clone()),
                _ => None,
            };
            Some(ProfileTranscriptSegment {
                offset: text("offset")?,
                text: text("text")?,
                source: text("source")?,
            })
        })
        .collect()
}

fn link_points_to(entry: &SlotEntry, type_id: &str, field: &str, target: &EntityId) -> bool {
    entry.slot.type_id.0 == type_id
        && matches!(&entry.slot.value, Value::Record(fields)
            if matches!(fields.get(field), Some(Value::EntityRef(id)) if id == target))
}

fn describe_related(entity: &SlotEntity, sources: BTreeSet<String>) -> Option<ProfileRelated> {
    let (kind, slot, field) = [
        (ProfileRelatedKind::Task, "Task", "title"),
        (ProfileRelatedKind::Person, "Person", "name"),
        (ProfileRelatedKind::Person, MAILBOX, "email"),
        (ProfileRelatedKind::Meeting, MEETING, "title"),
        (ProfileRelatedKind::Mail, MAIL, "title"),
        (ProfileRelatedKind::Request, REQUEST, "title"),
    ]
    .into_iter()
    .find_map(|(kind, type_id, field)| {
        unique_slot(entity, type_id).map(|slot| (kind, slot, field))
    })?;
    Some(ProfileRelated {
        id: entity.id.0.clone(),
        title: line(slot, field)?,
        start: (kind == ProfileRelatedKind::Meeting)
            .then(|| line(slot, "start"))
            .flatten(),
        due: unique_slot(entity, "Assignment").and_then(|assignment| line(assignment, "due")),
        status: line(slot, "status"),
        waiting: line(slot, "waiting"),
        kind,
        relation_sources: sources.into_iter().collect(),
    })
}

pub(crate) fn read(
    reader: &MemoryReader,
    id: &EntityId,
    context: ProfileContext,
    selected: &[ProfileField],
) -> WebResult<Option<EntityProfile>> {
    let Some(entity) = reader.slot_entity(id).map_err(WebError::internal)? else {
        return Ok(None);
    };
    let person = unique_slot(&entity, "Person");
    let meeting = unique_slot(&entity, MEETING);
    let task = unique_slot(&entity, "Task");
    let email = unique_slot(&entity, MAILBOX)
        .and_then(|slot| line(slot, "email"))
        .filter(|email| crate::demo_import::normalize_mailbox(&email.text).is_some());
    let (kind, name) = if let Some(person) = person {
        (ProfileKind::Person, line(person, "name"))
    } else if let Some(meeting) = meeting {
        (ProfileKind::Meeting, line(meeting, "title"))
    } else if let Some(task) = task {
        (ProfileKind::Task, line(task, "title"))
    } else if unique_slot(&entity, MAILBOX).is_some() {
        (ProfileKind::Person, email.clone())
    } else {
        return Ok(None);
    };
    let Some(name) = text_slot(&entity, "label").or(name) else {
        return Ok(None);
    };
    let role =
        person.and_then(|slot| line(slot, "position").or_else(|| line(slot, "role_for_leader")));
    let relationship = person
        .and_then(|slot| line(slot, "role_for_leader"))
        .filter(|value| Some(value) != role.as_ref());
    let mut seen = BTreeSet::new();
    let facts = text_slot(&entity, "phone")
        .into_iter()
        .chain(person.and_then(|slot| line(slot, "reports_to")))
        .chain(
            entity
                .slots
                .values()
                .filter(|entry| entry.slot.type_id.0 == FACT)
                .filter_map(|entry| line(entry, "text")),
        )
        .filter(|fact| role.as_ref() != Some(fact) && seen.insert(fact.text.clone()))
        .take(FACT_LIMIT)
        .collect();
    let detail = unique_slot(&entity, DETAIL);
    let assignment = unique_slot(&entity, "Assignment");
    let fields = [
        (
            ProfileField::About,
            meeting.and_then(|slot| line(slot, "about")),
        ),
        (
            ProfileField::Agenda,
            detail
                .filter(|_| kind == ProfileKind::Meeting)
                .and_then(|slot| line(slot, "agenda")),
        ),
        (
            ProfileField::Context,
            detail
                .filter(|_| kind == ProfileKind::Task)
                .and_then(|slot| line(slot, "context")),
        ),
        (
            ProfileField::Status,
            task.and_then(|slot| line(slot, "status")),
        ),
        (
            ProfileField::Due,
            assignment
                .filter(|_| kind == ProfileKind::Task)
                .and_then(|slot| line(slot, "due")),
        ),
    ];
    let focus = selected
        .iter()
        .filter_map(|field| {
            fields.iter().find_map(|(key, value)| {
                (key == field)
                    .then(|| value.clone())
                    .flatten()
                    .map(|value| ProfileRow {
                        field: *field,
                        value,
                    })
            })
        })
        .collect();
    let details = fields
        .into_iter()
        .filter_map(|(field, value)| {
            value
                .filter(|_| !selected.contains(&field))
                .map(|value| ProfileRow { field, value })
        })
        .collect();
    let note_slot = match context {
        ProfileContext::General => "note_general",
        ProfileContext::Calendar => "note_calendar",
        ProfileContext::Tasks => "note_tasks",
    };
    let agent_note = entity
        .slots
        .get(note_slot)
        .filter(|entry| entry.slot.type_id.0 == NOTE)
        .and_then(|slot| line(slot, "next_step"));

    let outgoing = reader
        .slot_links(&entity.id, LINK_BUDGET + 1)
        .map_err(WebError::internal)?;
    let incoming = reader
        .slot_backlinks(&entity.id, LINK_BUDGET + 1)
        .map_err(WebError::internal)?;
    let related_truncated = [outgoing.len(), incoming.len()]
        .into_iter()
        .any(|n| n > LINK_BUDGET as usize);
    let mut neighbors = BTreeMap::<_, (BTreeSet<_>, Vec<_>)>::new();
    for link in outgoing.into_iter().take(LINK_BUDGET as usize) {
        if matches!(
            (link.type_id.0.as_str(), link.field.as_str()),
            (LINK | ATTENDEE, "target") | ("Assignment", "owner")
        ) && link.target != entity.id
            && let Some(entry) = entity.slots.get(&link.name)
            && link_points_to(entry, &link.type_id.0, &link.field, &link.target)
        {
            neighbors
                .entry(link.target)
                .or_default()
                .0
                .insert(entry.source.clone());
        }
    }
    for link in incoming.into_iter().take(LINK_BUDGET as usize) {
        if link.from != entity.id
            && matches!(
                (link.type_id.0.as_str(), link.field.as_str()),
                (LINK | ATTENDEE, "target") | ("Assignment", "owner")
            )
        {
            neighbors
                .entry(link.from)
                .or_default()
                .1
                .push((link.name, link.type_id, link.field));
        }
    }
    let mut related = Vec::new();
    for (id, (mut sources, backlinks)) in neighbors {
        let Some(neighbor) = reader.slot_entity(&id).map_err(WebError::internal)? else {
            continue;
        };
        // Recheck incoming edges against the slot snapshot used for display.
        for (slot_name, type_id, field) in backlinks {
            if let Some(entry) = neighbor.slots.get(&slot_name)
                && link_points_to(entry, &type_id.0, &field, &entity.id)
            {
                sources.insert(entry.source.clone());
            }
        }
        if !sources.is_empty()
            && let Some(item) = describe_related(&neighbor, sources)
        {
            related.push(item);
        }
    }
    Ok(Some(EntityProfile {
        id: entity.id.0.clone(),
        name,
        role,
        relationship,
        email,
        kind,
        start: meeting.and_then(|slot| line(slot, "start")),
        end: meeting.and_then(|slot| line(slot, "end")),
        details,
        focus,
        agent_note,
        facts,
        related,
        related_truncated,
        transcript: meeting
            .and(unique_slot(&entity, MEETING_TRANSCRIPT))
            .and_then(transcript),
    }))
}
