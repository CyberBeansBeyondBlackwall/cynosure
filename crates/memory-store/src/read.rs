use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use cynosure_base_types::value_matches_type;
use cynosure_contract::types::{Bindings, ComponentName, EntityId, Value};
use rusqlite::{Connection, OptionalExtension, params};

use crate::{Error, Event, EventId, EventKind, MemoryStore, Result, SlotEventKind, projection};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Component {
    pub data: Bindings,
    pub event: EventId,
    pub source: String,
    pub at: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entity {
    pub id: EntityId,
    pub components: BTreeMap<ComponentName, Component>,
}

/// Exact typed equality of a declared top-level field. Entity references
/// (including inside collections) compare by current canonical identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributeFilter {
    pub component: ComponentName,
    pub field: String,
    pub value: Value,
}

/// One link per distinct target within a top-level component field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub from: EntityId,
    pub component: ComponentName,
    pub field: String,
    pub target: EntityId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchHit {
    Source {
        id: String,
    },
    Component {
        entity: EntityId,
        component: ComponentName,
        source: String,
    },
}

/// Blocking, read-only capability tied to one user. Each method observes a
/// SQLite snapshot. Async adapters should execute reads on a blocking lane.
#[derive(Clone)]
pub struct MemoryReader(pub(crate) Arc<MemoryStore>);

impl MemoryStore {
    pub fn reader(self: &Arc<Self>) -> MemoryReader {
        MemoryReader(self.clone())
    }
}

impl MemoryReader {
    /// Host-only locator for a separate connection to the same SQLite file
    /// (for example, to record tool audit rows). Never expose it to a model.
    pub fn database_path(&self) -> Result<PathBuf> {
        let db = self.0.db.lock().map_err(|_| Error::Poisoned)?;
        db.path()
            .map(Path::new)
            .filter(|path| path.is_absolute())
            .map(Path::to_path_buf)
            .ok_or(Error::Invalid("expected an absolute user database path"))
    }

    pub fn source(&self, id: &str) -> Result<Option<String>> {
        self.0.read_tx(|db| {
            Ok(db
                .query_row("SELECT body FROM memory_source WHERE id = ?1", [id], |r| {
                    r.get(0)
                })
                .optional()?)
        })
    }

    pub fn entity(&self, id: &EntityId) -> Result<Option<Entity>> {
        Ok(self.slot_entity(id)?.map(|entity| Entity {
            id: entity.id,
            components: entity
                .slots
                .into_iter()
                .filter_map(|(name, entry)| {
                    if name.as_str() != entry.slot.type_id.0 {
                        return None;
                    }
                    let Value::Record(data) = entry.slot.value else {
                        return None;
                    };
                    Some((
                        name.into(),
                        Component {
                            data,
                            event: entry.event,
                            source: entry.source,
                            at: entry.at,
                        },
                    ))
                })
                .collect(),
        }))
    }

    /// Find canonical entities matching every condition, in ID order. `after`
    /// is an exclusive result ID for pagination; no filter lists all entities.
    pub fn find(
        &self,
        components: &[ComponentName],
        attributes: &[AttributeFilter],
        after: Option<&EntityId>,
        limit: u32,
    ) -> Result<Vec<EntityId>> {
        let catalog = &self.0.catalog;
        let mut kinds = BTreeSet::new();
        for component in components {
            catalog.description(component)?;
            kinds.insert(component.as_str());
        }
        for attr in attributes {
            let schema = catalog.attribute_type(&attr.component, &attr.field)?;
            if !value_matches_type(
                &Value::Optional(Some(Box::new(attr.value.clone()))),
                &schema,
            ) {
                return Err(Error::Invalid(
                    "filter value does not match the attribute schema",
                ));
            }
            kinds.insert(&attr.component);
        }
        self.0.read_tx(|db| {
            let mut attributes = attributes.to_vec();
            for attr in &mut attributes { resolve_refs(db, &mut attr.value)?; }
            let mut output = Vec::new();
            let after = after.map_or("", |id| &id.0);
            let mut stmt;
            let (seed, mut rows) = if let Some(seed) = kinds.pop_first() {
                stmt = db.prepare("SELECT entity FROM memory_slot WHERE type_id = ?1 AND name = ?1 AND entity > ?2 ORDER BY entity")?;
                (Some(seed), stmt.query(params![seed, after])?)
            } else {
                stmt = db.prepare("SELECT id FROM memory_entity WHERE id > ?1 AND id = canonical ORDER BY id")?;
                (None, stmt.query([after])?)
            };
            let mut component = db.prepare("SELECT data FROM memory_slot WHERE entity = ?1 AND type_id = ?2 AND name = ?2")?;
            'entities: while output.len() < limit as usize {
                let Some(row) = rows.next()? else { break };
                let id: String = row.get(0)?;
                for kind in seed.into_iter().chain(kinds.iter().copied()) {
                    let raw: Option<String> = component.query_row(params![id, kind], |r| r.get(0)).optional()?;
                    let Some(raw) = raw else { continue 'entities };
                    let mut filters = attributes.iter().filter(|a| a.component == kind).peekable();
                    if filters.peek().is_some() {
                        let mut value: Value = serde_json::from_str(&raw)?;
                        resolve_refs(db, &mut value)?;
                        let Value::Record(data) = value else { continue 'entities };
                        if !filters.all(|a| data.get(&a.field) == Some(&a.value)) { continue 'entities; }
                    }
                }
                output.push(EntityId(id));
            }
            Ok(output)
        })
    }

    /// Query current outgoing links with canonical destinations. Forward
    /// references to entities not yet recorded retain the supplied ID.
    pub fn links(&self, id: &EntityId, limit: u32) -> Result<Vec<Link>> {
        Ok(self
            .slot_links(id, limit)?
            .into_iter()
            .map(Link::from)
            .collect())
    }

    /// Lookup inbound links via all current aliases of the target. Links to an
    /// unrecorded target can be looked up by its original ID.
    pub fn backlinks(&self, id: &EntityId, limit: u32) -> Result<Vec<Link>> {
        Ok(self
            .slot_backlinks(id, limit)?
            .into_iter()
            .map(Link::from)
            .collect())
    }

    /// Search an FTS5 literal phrase (not FTS syntax). Returns up to `limit`
    /// per hit type, ordered by relevance separately for each type.
    pub fn search(&self, text: &str, limit: u32) -> Result<Vec<SearchHit>> {
        Ok(self
            .search_slots(text, limit)?
            .into_iter()
            .map(|hit| match hit {
                crate::SlotSearchHit::Source { id } => SearchHit::Source { id },
                crate::SlotSearchHit::Slot {
                    entity,
                    name,
                    source,
                    ..
                } => SearchHit::Component {
                    entity,
                    component: name.into(),
                    source,
                },
            })
            .collect())
    }

    /// Staging-only record-shaped view. Use slot_history for all events.
    pub fn history(&self, id: &EntityId, after: EventId, limit: u32) -> Result<Vec<Event>> {
        let mut events = Vec::new();
        let mut cursor = after;
        while events.len() < limit as usize {
            let page = self.slot_history(id, cursor, limit - events.len() as u32)?;
            if page.is_empty() {
                break;
            }
            for event in page {
                cursor = event.id;
                let kind = match event.kind {
                    SlotEventKind::Set {
                        entity,
                        name,
                        slot:
                            cynosure_contract::slot::Slot {
                                type_id,
                                value: Value::Record(data),
                            },
                    } if name.as_str() == type_id.0 => EventKind::Set {
                        entity,
                        component: name.into(),
                        data,
                    },
                    SlotEventKind::Remove {
                        entity,
                        name,
                        type_id,
                    } if name.as_str() == type_id.0 => EventKind::Remove {
                        entity,
                        component: name.into(),
                    },
                    SlotEventKind::Merge { from, into } => EventKind::Merge { from, into },
                    SlotEventKind::MergeTag { from, into } => EventKind::MergeTag { from, into },
                    SlotEventKind::UndoMerge { merge } => EventKind::UndoMerge { merge },
                    SlotEventKind::AddTag { entity, tag } => EventKind::AddTag { entity, tag },
                    _ => continue,
                };
                events.push(Event {
                    id: event.id,
                    at: event.at,
                    source: event.source,
                    invocation: event.invocation,
                    kind,
                });
            }
        }
        Ok(events)
    }
}

pub(crate) fn resolve_refs(db: &Connection, value: &mut Value) -> Result<()> {
    match value {
        Value::Record(values) => {
            for value in values.values_mut() {
                resolve_refs(db, value)?;
            }
        }
        Value::List(values) | Value::Tuple(values) => {
            for value in values {
                resolve_refs(db, value)?;
            }
        }
        Value::Optional(Some(value))
        | Value::Sum {
            payload: Some(value),
            ..
        } => resolve_refs(db, value)?,
        Value::EntityRef(id) => {
            if let Some(root) = projection::canonical(db, id)? {
                *id = root;
            }
        }
        _ => {}
    }
    Ok(())
}

impl From<crate::SlotLink> for Link {
    fn from(link: crate::SlotLink) -> Self {
        Self {
            from: link.from,
            component: link.name.into(),
            field: link.field,
            target: link.target,
        }
    }
}
