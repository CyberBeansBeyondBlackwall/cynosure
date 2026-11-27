//! A source-backed display projection, independent of chat and memory debug DTOs.
use std::collections::{BTreeMap, BTreeSet};

use axum::{
    Json, Router,
    extract::{Query, rejection::QueryRejection},
    routing::get,
};
use cynosure_base_types::ComponentCatalog;
use cynosure_contract::types::{ComponentDescription, EntityId, Type, Value};
use cynosure_memory_store::{MemoryReader, SlotEntity, SlotEntry};
use serde::Deserialize;

use super::{MockUser, SelectedUser, WebError, WebResult, blocking};
use crate::api::{EntityProfile, ProfileLine, ProfileRelated, ProfileRelatedKind};

const LINK_BUDGET: u32 = 200;
const FACT_LIMIT: usize = 12;
const LINE_LIMIT: usize = 240;
const FACT: &str = "ProfileFact";
const LINK: &str = "ProfileLink";
const MAIL: &str = "ProfileMail";
const REQUEST: &str = "ProfileRequest";

pub(crate) fn register_components(catalog: &mut ComponentCatalog) -> crate::Result<()> {
    for (name, fields) in [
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
    Ok(())
}

pub(super) fn routes() -> Router<MockUser> {
    Router::new().route("/entity-profile", get(get_profile))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileQuery {
    id: String,
}

async fn get_profile(
    SelectedUser(user): SelectedUser,
    query: Result<Query<ProfileQuery>, QueryRejection>,
) -> WebResult<Json<EntityProfile>> {
    let Query(query) = query?;
    if query.id.trim().is_empty() {
        return Err(WebError::bad_request());
    }
    blocking(move || {
        let reader = user.host.memory.reader();
        let id = EntityId(query.id);
        read(&reader, &id)?.map(Json).ok_or_else(WebError::missing)
    })
    .await
}

fn line(entry: &SlotEntry, field: &str) -> Option<ProfileLine> {
    let Value::Record(fields) = &entry.slot.value else {
        return None;
    };
    let text = match fields.get(field)? {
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

fn link_points_to(entry: &SlotEntry, type_id: &str, field: &str, target: &EntityId) -> bool {
    entry.slot.type_id.0 == type_id
        && matches!(&entry.slot.value, Value::Record(fields)
            if matches!(fields.get(field), Some(Value::EntityRef(id)) if id == target))
}

fn describe_related(entity: &SlotEntity, sources: BTreeSet<String>) -> Option<ProfileRelated> {
    let (kind, slot) = [
        (ProfileRelatedKind::Task, "Task"),
        (ProfileRelatedKind::Mail, MAIL),
        (ProfileRelatedKind::Request, REQUEST),
    ]
    .into_iter()
    .find_map(|(kind, type_id)| unique_slot(entity, type_id).map(|slot| (kind, slot)))?;
    Some(ProfileRelated {
        id: entity.id.0.clone(),
        title: line(slot, "title")?,
        due: unique_slot(entity, "Assignment").and_then(|assignment| line(assignment, "due")),
        status: line(slot, "status"),
        waiting: line(slot, "waiting"),
        kind,
        relation_sources: sources.into_iter().collect(),
    })
}

fn read(reader: &MemoryReader, id: &EntityId) -> WebResult<Option<EntityProfile>> {
    let Some(entity) = reader.slot_entity(id).map_err(WebError::internal)? else {
        return Ok(None);
    };
    let Some(person) = unique_slot(&entity, "Person") else {
        return Ok(None);
    };
    let Some(name) = line(person, "name") else {
        return Ok(None);
    };
    let role = line(person, "position").or_else(|| line(person, "role_for_leader"));
    let mut seen = BTreeSet::new();
    let facts = ["role_for_leader", "reports_to"]
        .into_iter()
        .filter_map(|field| line(person, field))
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
        if link.type_id.0 == LINK
            && link.field == "target"
            && link.target != entity.id
            && let Some(entry) = entity.slots.get(&link.name)
            && link_points_to(entry, LINK, "target", &link.target)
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
                (LINK, "target") | ("Assignment", "owner")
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
        id: entity.id.0,
        name,
        role,
        facts,
        related,
        related_truncated,
    }))
}
