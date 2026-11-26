use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use cynosure_base_types::value_matches_type;
use cynosure_contract::{
    channel::{InvocationId, InvocationRef, RunId},
    types::{Bindings, ComponentName, EntityId, Value},
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::{Error, Event, EventId, MemoryStore, Result, projection};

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
        self.0.read_tx(|db| {
            let Some(id) = projection::canonical(db, id)? else { return Ok(None) };
            let mut stmt = db.prepare("SELECT c.kind, c.data, e.seq, e.source, e.at FROM memory_component c JOIN memory_event e ON e.seq = c.seq WHERE c.entity = ?1")?;
            let mut rows = stmt.query([&id.0])?;
            let mut components = BTreeMap::new();
            while let Some(row) = rows.next()? {
                let data: String = row.get(1)?;
                let mut data: Bindings = serde_json::from_str(&data)?;
                for value in data.values_mut() { resolve_refs(db, value)?; }
                components.insert(row.get(0)?, Component { data, event: row.get(2)?, source: row.get(3)?, at: row.get(4)? });
            }
            Ok(Some(Entity { id, components }))
        })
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
                stmt = db.prepare("SELECT entity FROM memory_component WHERE kind = ?1 AND entity > ?2 ORDER BY entity")?;
                (Some(seed), stmt.query(params![seed, after])?)
            } else {
                stmt = db.prepare("SELECT id FROM memory_entity WHERE id > ?1 AND id = canonical ORDER BY id")?;
                (None, stmt.query([after])?)
            };
            let mut component = db.prepare("SELECT data FROM memory_component WHERE entity = ?1 AND kind = ?2")?;
            'entities: while output.len() < limit as usize {
                let Some(row) = rows.next()? else { break };
                let id: String = row.get(0)?;
                for kind in seed.into_iter().chain(kinds.iter().copied()) {
                    let raw: Option<String> = component.query_row(params![id, kind], |r| r.get(0)).optional()?;
                    let Some(raw) = raw else { continue 'entities };
                    let mut filters = attributes.iter().filter(|a| a.component == kind).peekable();
                    if filters.peek().is_some() {
                        let mut data: Bindings = serde_json::from_str(&raw)?;
                        for value in data.values_mut() { resolve_refs(db, value)?; }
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
        self.read_links(
            id,
            limit,
            "SELECT DISTINCT c.entity, c.kind, l.field, coalesce(t.canonical, l.target)
            FROM memory_component c JOIN memory_link l ON l.component = c.rowid
            LEFT JOIN memory_entity t ON t.id = l.target
            WHERE c.entity = ?1 ORDER BY 2, 3, 4 LIMIT ?2",
        )
    }

    /// Lookup inbound links via all current aliases of the target. Links to an
    /// unrecorded target can be looked up by its original ID.
    pub fn backlinks(&self, id: &EntityId, limit: u32) -> Result<Vec<Link>> {
        self.read_links(
            id,
            limit,
            "SELECT DISTINCT c.entity, c.kind, l.field, ?1
            FROM (SELECT id FROM memory_entity WHERE canonical = ?1 UNION SELECT ?1) aliases
            CROSS JOIN memory_link l ON l.target = aliases.id
            JOIN memory_component c ON c.rowid = l.component
            ORDER BY 1, 2, 3 LIMIT ?2",
        )
    }

    fn read_links(&self, id: &EntityId, limit: u32, sql: &str) -> Result<Vec<Link>> {
        self.0.read_tx(|db| {
            let root = projection::canonical(db, id)?.unwrap_or_else(|| id.clone());
            let mut stmt = db.prepare(sql)?;
            let rows = stmt.query_map(params![root.0, limit], |r| {
                Ok(Link {
                    from: EntityId(r.get(0)?),
                    component: r.get(1)?,
                    field: r.get(2)?,
                    target: EntityId(r.get(3)?),
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Search an FTS5 literal phrase (not FTS syntax). Returns up to `limit`
    /// per hit type, ordered by relevance separately for each type.
    pub fn search(&self, text: &str, limit: u32) -> Result<Vec<SearchHit>> {
        if text.trim().is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let phrase = format!("\"{}\"", text.trim().replace('"', "\"\""));
        self.0.read_tx(|db| {
            let mut source = db.prepare("SELECT s.id FROM memory_source_fts f JOIN memory_source s ON s.rowid = f.rowid WHERE memory_source_fts MATCH ?1 ORDER BY f.rank, s.id LIMIT ?2")?;
            let mut hits: Vec<_> = source.query_map(params![phrase, limit], |r| Ok(SearchHit::Source { id: r.get(0)? }))?.collect::<rusqlite::Result<_>>()?;
            let mut components = db.prepare("SELECT c.entity, c.kind, e.source FROM memory_component_fts f JOIN memory_component c ON c.rowid = f.rowid JOIN memory_event e ON e.seq = c.seq WHERE memory_component_fts MATCH ?1 ORDER BY f.rank, c.entity, c.kind LIMIT ?2")?;
            for hit in components.query_map(params![phrase, limit], |r| Ok(SearchHit::Component { entity: EntityId(r.get(0)?), component: r.get(1)?, source: r.get(2)? }))? {
                hits.push(hit?);
            }
            Ok(hits)
        })
    }

    /// Durable history of the addressed ID and its current aliases. Besides
    /// component operations this includes merges and undo events indexed on
    /// those IDs. Event payloads retain original IDs and values.
    pub fn history(&self, id: &EntityId, after: EventId, limit: u32) -> Result<Vec<Event>> {
        self.0.read_tx(|db| {
            let root = projection::canonical(db, id)?.unwrap_or_else(|| id.clone());
            let mut stmt = db.prepare("SELECT e.seq, e.source, e.at, e.change, e.run, e.activation FROM (
                SELECT DISTINCT i.seq FROM (SELECT id FROM memory_entity WHERE canonical = ?1 UNION SELECT ?1) aliases
                CROSS JOIN memory_event_entity i ON i.entity = aliases.id WHERE i.seq > ?2
                ORDER BY i.seq LIMIT ?3) ids CROSS JOIN memory_event e ON e.seq = ids.seq ORDER BY e.seq")?;
            let mut rows = stmt.query(params![root.0, after, limit])?;
            let mut events = Vec::new();
            while let Some(r) = rows.next()? {
                let change: String = r.get(3)?;
                let invocation = match r.get::<_, Option<String>>(4)? {
                    Some(run) => Some(InvocationRef { run: RunId(run), invocation: InvocationId(r.get(5)?) }),
                    None => None,
                };
                events.push(Event { id: r.get(0)?, source: r.get(1)?, at: r.get(2)?, kind: serde_json::from_str(&change)?, invocation });
            }
            Ok(events)
        })
    }
}

fn resolve_refs(db: &Connection, value: &mut Value) -> Result<()> {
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
