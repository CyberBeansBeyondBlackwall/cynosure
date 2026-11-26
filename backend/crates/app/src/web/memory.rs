use axum::{
    Json,
    extract::{Query, rejection::QueryRejection},
};
use std::collections::{BTreeMap, BTreeSet};

use cynosure_contract::types::{EntityId, Value};
use cynosure_memory_store::{MemoryReader, SlotEventKind};
use serde::Deserialize;

use super::{SelectedUser, WebError, WebResult, blocking, event_after, page, page_limit};
use crate::api;

#[derive(Deserialize)]
pub(super) struct Browse {
    #[serde(default)]
    q: String,
    tag: Option<String>,
    after: Option<String>,
    limit: Option<u32>,
}

pub(super) async fn entities(
    SelectedUser(user): SelectedUser,
    query: Result<Query<Browse>, QueryRejection>,
) -> WebResult<Json<api::EntityPage>> {
    let Query(q) = query?;
    let limit = page_limit(q.limit)?;
    let (ids, next_after) = blocking(move || {
        let rows = user
            .host
            .memory
            .reader()
            .browse_entities(
                &q.q,
                q.tag.map(EntityId).as_ref(),
                q.after.map(EntityId).as_ref(),
                limit + 1,
            )
            .map_err(WebError::internal)?;
        Ok(page(
            rows.into_iter().map(|id| id.0).collect(),
            limit,
            String::clone,
        ))
    })
    .await?;
    Ok(Json(api::EntityPage { ids, next_after }))
}

#[derive(Deserialize)]
pub(super) struct EntityQuery {
    id: String,
    after: Option<String>,
    limit: Option<u32>,
}

pub(super) async fn entity(
    SelectedUser(user): SelectedUser,
    query: Result<Query<EntityQuery>, QueryRejection>,
) -> WebResult<Json<api::EntityDetail>> {
    let Query(q) = query?;
    let limit = page_limit(q.limit)?;
    let after = event_after(q.after.as_deref())?;
    blocking(move || {
        let reader = user.host.memory.reader();
        let id = EntityId(q.id);
        let entity = reader
            .slot_entity(&id)
            .map_err(WebError::internal)?
            .ok_or_else(WebError::missing)?;
        let rows = reader
            .slot_history(&id, after, limit + 1)
            .map_err(WebError::internal)?;
        let (rows, next_history_after) = page(rows, limit, |row| row.id.to_string());
        let mut tags = BTreeSet::new();
        for c in entity.slots.values() {
            tag_marks(&c.slot, &mut tags);
        }
        let slots = entity
            .slots
            .into_iter()
            .map(|(name, c)| {
                Ok((
                    name.into(),
                    api::SlotEntry {
                        type_id: c.slot.type_id.0,
                        value: serde_json::to_value(c.slot.value).map_err(WebError::internal)?,
                        event: c.event.to_string(),
                        source: c.source,
                        at: c.at,
                    },
                ))
            })
            .collect::<WebResult<_>>()?;
        let history = rows
            .into_iter()
            .map(|row| {
                let (run, invocation) = row
                    .invocation
                    .map_or((None, None), |i| (Some(i.run.0), Some(i.invocation.0)));
                match &row.kind {
                    SlotEventKind::AddTag { tag, .. } => {
                        tags.insert(tag.clone());
                    }
                    SlotEventKind::MergeTag { from, into } => {
                        tags.extend([from.clone(), into.clone()]);
                    }
                    _ => (),
                }
                let deltas = row
                    .changes
                    .into_iter()
                    .map(|delta| {
                        let mut project =
                            |version: Option<cynosure_memory_store::SlotVersion>| -> WebResult<_> {
                                version
                                    .map(|v| {
                                        tag_marks(&v.slot, &mut tags);
                                        serde_json::to_value(v.slot.value)
                                            .map_err(WebError::internal)
                                    })
                                    .transpose()
                            };
                        Ok(api::HistoryDelta {
                            entity: delta.entity.0,
                            name: delta.name.into(),
                            before: project(delta.before)?,
                            after: project(delta.after)?,
                        })
                    })
                    .collect::<WebResult<_>>()?;
                Ok(api::HistoryEvent {
                    id: row.id.to_string(),
                    source: row.source,
                    at: row.at,
                    deltas,
                    run,
                    invocation,
                    change: serde_json::to_value(row.kind).map_err(WebError::internal)?,
                })
            })
            .collect::<WebResult<_>>()?;
        Ok(Json(api::EntityDetail {
            id: entity.id.0,
            time_zone: user.time_zone,
            tag_labels: tag_labels(&reader, tags)?,
            slots,
            history,
            next_history_after,
        }))
    })
    .await
}

fn tag_marks(slot: &cynosure_contract::slot::Slot, tags: &mut BTreeSet<EntityId>) {
    if slot.type_id.0 == "memory.TagMarks"
        && let Value::Record(fields) = &slot.value
        && let Some(Value::List(items)) = fields.get("tags")
    {
        tags.extend(items.iter().filter_map(|item| match item {
            Value::EntityRef(id) => Some(id.clone()),
            _ => None,
        }));
    }
}

fn tag_labels(
    reader: &MemoryReader,
    tags: BTreeSet<EntityId>,
) -> WebResult<BTreeMap<String, String>> {
    let mut labels = BTreeMap::new();
    for id in tags {
        let Some(entity) = reader.slot_entity(&id).map_err(WebError::internal)? else {
            continue;
        };
        for slot in entity.slots.values() {
            if slot.slot.type_id.0 == "memory.Tag"
                && let Value::Record(fields) = &slot.slot.value
                && let Some(Value::Text(label)) = fields.get("label")
            {
                labels.insert(id.0, label.clone());
                break;
            }
        }
    }
    Ok(labels)
}

#[derive(Deserialize)]
pub(super) struct SourceQuery {
    id: String,
}

pub(super) async fn source(
    SelectedUser(user): SelectedUser,
    query: Result<Query<SourceQuery>, QueryRejection>,
) -> WebResult<Json<api::Source>> {
    let Query(q) = query?;
    blocking(move || {
        let text = user
            .host
            .memory
            .reader()
            .source(&q.id)
            .map_err(WebError::internal)?
            .ok_or_else(WebError::missing)?;
        Ok(Json(api::Source { id: q.id, text }))
    })
    .await
}

#[derive(Deserialize)]
pub(super) struct TagsQuery {
    after: Option<String>,
    limit: Option<u32>,
}

pub(super) async fn tags(
    SelectedUser(user): SelectedUser,
    query: Result<Query<TagsQuery>, QueryRejection>,
) -> WebResult<Json<api::TagPage>> {
    let Query(q) = query?;
    let limit = page_limit(q.limit)?;
    blocking(move || {
        let rows = user
            .host
            .memory
            .reader()
            .approved_tags(q.after.map(EntityId).as_ref(), limit + 1)
            .map_err(WebError::internal)?;
        let (rows, next_after) = page(rows, limit, |(id, _)| id.0.clone());
        let tags = rows
            .into_iter()
            .map(|(id, label)| api::Tag { id: id.0, label })
            .collect();
        Ok(Json(api::TagPage { tags, next_after }))
    })
    .await
}
