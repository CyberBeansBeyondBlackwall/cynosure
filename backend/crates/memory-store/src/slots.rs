use std::collections::{BTreeMap, BTreeSet};

use cynosure_base_types::{SlotResolution, timestamp_is_valid, value_matches_type};
use cynosure_contract::{
    channel::{InvocationId, InvocationRef, RunId},
    slot::{Slot, SlotName, SlotReadSpec, SlotSelector, SlotTypeId, Slots},
    types::{Bindings, EntityId, Type, Value},
};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{Error, EventId, MemoryReader, Result, SlotEventKind, projection, read::resolve_refs};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotEntry {
    pub slot: Slot,
    pub event: EventId,
    pub source: String,
    pub at: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotEntity {
    pub id: EntityId,
    pub slots: BTreeMap<SlotName, SlotEntry>,
}

impl SlotEntity {
    pub fn values(&self) -> Slots {
        self.slots
            .iter()
            .map(|(name, entry)| (name.clone(), entry.slot.clone()))
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlotLookup {
    Missing,
    Unique { name: SlotName, entry: SlotEntry },
    Ambiguous(Vec<SlotName>),
}

/// An existential filter. With no name, any slot of this nominal type may
/// match. Reading a single value is different: it reports ambiguity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotFilter {
    pub selector: SlotSelector,
    pub value: Option<Value>,
}

/// All given top-level field values must match in one slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotFieldFilter {
    pub selector: SlotSelector,
    pub fields: Bindings,
}

/// All bounds in a group must hold on one slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotTimeFilter {
    pub selector: SlotSelector,
    pub bounds: Vec<TimeBound>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeBound {
    /// None targets a scalar Time slot. A field targets a record's Time field.
    pub field: Option<String>,
    pub op: TimeComparison,
    pub at: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeComparison {
    Lt,
    Le,
    Gt,
    Ge,
}

impl TimeComparison {
    fn matches(self, value: OffsetDateTime, at: OffsetDateTime) -> bool {
        match self {
            Self::Lt => value < at,
            Self::Le => value <= at,
            Self::Gt => value > at,
            Self::Ge => value >= at,
        }
    }
}

struct TimePredicate<'a> {
    field: Option<&'a str>,
    op: TimeComparison,
    at: OffsetDateTime,
}

impl TimePredicate<'_> {
    fn matches(&self, value: &Value) -> bool {
        let value = match (self.field, value) {
            (None, value) => Some(value),
            (Some(field), Value::Record(data)) => data.get(field),
            _ => None,
        };
        matches!(value, Some(Value::Time(time))
            if OffsetDateTime::parse(time, &Rfc3339)
                .is_ok_and(|time| self.op.matches(time, self.at)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotLink {
    pub from: EntityId,
    pub name: SlotName,
    pub type_id: SlotTypeId,
    /// Top-level record field, or empty for a non-record slot.
    pub field: String,
    pub target: EntityId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlotSearchHit {
    Source {
        id: String,
    },
    Slot {
        entity: EntityId,
        name: SlotName,
        type_id: SlotTypeId,
        event: EventId,
        source: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotVersion {
    pub slot: Slot,
    pub event: EventId,
}

/// Raw projected values before/after the event as originally committed.
/// A merge can move a slot without changing its original writing event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotDelta {
    pub entity: EntityId,
    pub name: SlotName,
    pub before: Option<SlotVersion>,
    pub after: Option<SlotVersion>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotEvent {
    pub id: EventId,
    pub source: String,
    pub at: String,
    pub kind: SlotEventKind,
    pub invocation: Option<InvocationRef>,
    pub changes: Vec<SlotDelta>,
}

fn slot_name(text: String) -> Result<SlotName> {
    text.try_into()
        .map_err(|_| Error::Invalid("invalid stored slot name"))
}

impl MemoryReader {
    /// Resolve aliases, then read all slots and their provenance in one snapshot.
    pub fn slot_entity(&self, id: &EntityId) -> Result<Option<SlotEntity>> {
        self.0.read_tx(|db| {
            let Some(id) = projection::canonical(db, id)? else { return Ok(None) };
            let mut stmt = db.prepare("SELECT c.name, c.type_id, c.data, e.seq, e.source, e.at FROM memory_slot c JOIN memory_event e ON e.seq = c.seq WHERE c.entity = ?1")?;
            let mut rows = stmt.query([&id.0])?;
            let mut slots = BTreeMap::new();
            while let Some(row) = rows.next()? {
                let mut value = serde_json::from_str(&row.get::<_, String>(2)?)?;
                resolve_refs(db, &mut value)?;
                slots.insert(slot_name(row.get(0)?)?, SlotEntry { slot: Slot { type_id: SlotTypeId(row.get(1)?), value }, event: row.get(3)?, source: row.get(4)?, at: row.get(5)? });
            }
            Ok(Some(SlotEntity { id, slots }))
        })
    }

    pub fn lookup_slot(&self, id: &EntityId, selector: &SlotSelector) -> Result<SlotLookup> {
        let catalog = &self.0.catalog;
        catalog.slot_schema(&selector.type_id)?;
        let Some(mut entity) = self.slot_entity(id)? else {
            return Ok(SlotLookup::Missing);
        };
        Ok(match catalog.resolve_slot(&entity.values(), selector)? {
            SlotResolution::Missing => SlotLookup::Missing,
            SlotResolution::Unique { name, .. } => SlotLookup::Unique {
                name: name.clone(),
                entry: entity.slots.remove(name).expect("resolved from snapshot"),
            },
            SlotResolution::Ambiguous(names) => SlotLookup::Ambiguous(names),
        })
    }

    /// Execute a typed read; absent returns Optional(None), ambiguity is an error.
    pub fn read_slot(&self, id: &EntityId, spec: &SlotReadSpec) -> Result<Value> {
        self.0.catalog.validate_slot_read(spec)?;
        match self.lookup_slot(id, &spec.selector)? {
            SlotLookup::Missing => Ok(Value::Optional(None)),
            SlotLookup::Unique { entry, .. } => {
                Ok(Value::Optional(Some(Box::new(entry.slot.value))))
            }
            SlotLookup::Ambiguous(names) => {
                Err(cynosure_base_types::SlotError::Ambiguous(names).into())
            }
        }
    }

    /// Reusable names for a type, descending usage then ascending exact name.
    /// Counts cover only current canonical slots, not aliases or history.
    pub fn slot_name_counts(
        &self,
        type_id: &SlotTypeId,
        limit: u32,
    ) -> Result<Vec<(SlotName, u64)>> {
        self.0.catalog.slot_schema(type_id)?;
        self.0.read_tx(|db| {
            let mut stmt = db.prepare("SELECT name, count(*) AS usage FROM memory_slot WHERE type_id = ?1 GROUP BY name ORDER BY usage DESC, name LIMIT ?2")?;
            let mut rows = stmt.query(params![type_id.0, limit])?;
            let mut counts = Vec::new();
            while let Some(row) = rows.next()? { counts.push((slot_name(row.get(0)?)?, row.get::<_, i64>(1)? as u64)); }
            Ok(counts)
        })
    }

    /// Find canonical entities satisfying all filters. Values compare exactly
    /// after canonicalizing references, including those in nested values.
    pub fn find_slots(
        &self,
        filters: &[SlotFilter],
        after: Option<&EntityId>,
        limit: u32,
    ) -> Result<Vec<EntityId>> {
        self.find_slots_with_fields(filters, &[], after, limit)
    }

    /// Like find_slots, with additional typed record-field predicates.
    pub fn find_slots_with_fields(
        &self,
        filters: &[SlotFilter],
        fields: &[SlotFieldFilter],
        after: Option<&EntityId>,
        limit: u32,
    ) -> Result<Vec<EntityId>> {
        self.find_slots_with_time(filters, fields, &[], after, limit)
    }

    /// Find canonical entities by typed equality and time bounds. Validate
    /// every predicate against the slot catalog before reading the projection.
    pub fn find_slots_with_time(
        &self,
        filters: &[SlotFilter],
        fields: &[SlotFieldFilter],
        time: &[SlotTimeFilter],
        after: Option<&EntityId>,
        limit: u32,
    ) -> Result<Vec<EntityId>> {
        for filter in filters {
            let schema = self.0.catalog.slot_schema(&filter.selector.type_id)?;
            if filter
                .value
                .as_ref()
                .is_some_and(|value| !value_matches_type(value, &schema))
            {
                return Err(Error::Invalid("filter value does not match slot type"));
            }
        }
        for filter in fields {
            let Type::Record(schema) = self.0.catalog.slot_schema(&filter.selector.type_id)? else {
                return Err(Error::Invalid("field filters require a record slot type"));
            };
            for (name, value) in &filter.fields {
                if !schema
                    .get(name)
                    .is_some_and(|ty| value_matches_type(value, ty))
                {
                    return Err(Error::Invalid(
                        "field filter does not match the slot schema",
                    ));
                }
            }
        }
        let time = time
            .iter()
            .map(|filter| {
                let schema = self.0.catalog.slot_schema(&filter.selector.type_id)?;
                if filter.bounds.is_empty() {
                    return Err(Error::Invalid("at least one time bound is required"));
                }
                let bounds = filter
                    .bounds
                    .iter()
                    .map(|bound| {
                        let ty = match (&bound.field, &schema) {
                            (None, ty) => Some(ty),
                            (Some(field), Type::Record(fields)) => fields.get(field),
                            _ => None,
                        };
                        if ty != Some(&Type::Time) {
                            return Err(Error::Invalid(
                                "time bound requires a Time slot or record field",
                            ));
                        }
                        if !timestamp_is_valid(&bound.at) {
                            return Err(Error::Invalid("time bound requires an RFC 3339 instant"));
                        }
                        let at = OffsetDateTime::parse(&bound.at, &Rfc3339).map_err(|_| {
                            Error::Invalid("time bound requires an RFC 3339 instant")
                        })?;
                        Ok(TimePredicate {
                            field: bound.field.as_deref(),
                            op: bound.op,
                            at,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok((&filter.selector, bounds))
            })
            .collect::<Result<Vec<_>>>()?;
        self.0.read_tx(|db| {
            let mut filters = filters.to_vec();
            for filter in &mut filters { if let Some(value) = &mut filter.value { resolve_refs(db, value)?; } }
            let mut fields = fields.to_vec();
            for filter in &mut fields {
                for value in filter.fields.values_mut() { resolve_refs(db, value)?; }
            }
            let predicates = || filters.iter().map(|f| (&f.selector, f.value.as_ref(), None, &[][..]))
                .chain(fields.iter().map(|f| (&f.selector, None, Some(&f.fields), &[][..])))
                .chain(time.iter().map(|(selector, bounds)| (*selector, None, None, bounds.as_slice())));
            let after = after.map_or("", |id| &id.0);
            let mut seed;
            let mut candidates = match predicates().next().map(|(selector, ..)| selector) {
                Some(SlotSelector { type_id, name: Some(name) }) => {
                    seed = db.prepare("SELECT entity FROM memory_slot WHERE type_id = ?1 AND name = ?2 AND entity > ?3 ORDER BY entity")?;
                    seed.query(params![type_id.0, name.as_str(), after])?
                }
                Some(SlotSelector { type_id, name: None }) => {
                    seed = db.prepare("SELECT DISTINCT entity FROM memory_slot WHERE type_id = ?1 AND entity > ?2 ORDER BY entity")?;
                    seed.query(params![type_id.0, after])?
                }
                None => {
                    seed = db.prepare("SELECT id FROM memory_entity WHERE id > ?1 AND id = canonical ORDER BY id")?;
                    seed.query([after])?
                }
            };
            let mut typed = db.prepare("SELECT data FROM memory_slot WHERE entity = ?1 AND type_id = ?2")?;
            let mut named = db.prepare("SELECT data FROM memory_slot WHERE entity = ?1 AND type_id = ?2 AND name = ?3")?;
            let mut result = Vec::new();
            'next_entity: while result.len() < limit as usize {
                let Some(row) = candidates.next()? else { break };
                let id: String = row.get(0)?;
                for (selector, expected, fields, bounds) in predicates() {
                    let ty = &selector.type_id.0;
                    let mut rows = match &selector.name {
                        Some(name) => named.query(params![id, ty, name.as_str()])?,
                        None => typed.query(params![id, ty])?,
                    };
                    let mut found = false;
                    while let Some(row) = rows.next()? {
                        if expected.is_some() || fields.is_some() || !bounds.is_empty() {
                            let mut value = serde_json::from_str(&row.get::<_, String>(0)?)?;
                            resolve_refs(db, &mut value)?;
                            if expected.is_some_and(|expected| &value != expected) || !bounds.iter().all(|bound| bound.matches(&value)) { continue; }
                            if let Some(fields) = fields {
                                let Value::Record(data) = value else { continue };
                                if !fields.iter().all(|(name, value)| data.get(name) == Some(value)) { continue; }
                            }
                        }
                        found = true;
                        break;
                    }
                    if !found { continue 'next_entity; }
                }
                result.push(EntityId(id));
            }
            Ok(result)
        })
    }

    pub fn slot_links(&self, id: &EntityId, limit: u32) -> Result<Vec<SlotLink>> {
        self.read_slot_links(
            id,
            limit,
            "SELECT DISTINCT c.entity, c.name, l.field, coalesce(t.canonical, l.target), c.type_id
            FROM memory_slot c JOIN memory_link l ON l.component = c.rowid
            LEFT JOIN memory_entity t ON t.id = l.target
            WHERE c.entity = ?1 ORDER BY 2, 3, 4 LIMIT ?2",
        )
    }

    pub fn slot_backlinks(&self, id: &EntityId, limit: u32) -> Result<Vec<SlotLink>> {
        self.read_slot_links(
            id,
            limit,
            "SELECT DISTINCT c.entity, c.name, l.field, ?1, c.type_id
            FROM (SELECT id FROM memory_entity WHERE canonical = ?1 UNION SELECT ?1) aliases
            CROSS JOIN memory_link l ON l.target = aliases.id
            JOIN memory_slot c ON c.rowid = l.component
            ORDER BY 1, 2, 3 LIMIT ?2",
        )
    }

    fn read_slot_links(&self, id: &EntityId, limit: u32, sql: &str) -> Result<Vec<SlotLink>> {
        self.0.read_tx(|db| {
            let root = projection::canonical(db, id)?.unwrap_or_else(|| id.clone());
            let mut stmt = db.prepare(sql)?;
            let mut rows = stmt.query(params![root.0, limit])?;
            let mut links = Vec::new();
            while let Some(row) = rows.next()? {
                links.push(SlotLink {
                    from: EntityId(row.get(0)?),
                    name: slot_name(row.get(1)?)?,
                    field: row.get(2)?,
                    target: EntityId(row.get(3)?),
                    type_id: SlotTypeId(row.get(4)?),
                });
            }
            Ok(links)
        })
    }

    /// Literal phrase search, with a separate limit per hit type.
    pub fn search_slots(&self, text: &str, limit: u32) -> Result<Vec<SlotSearchHit>> {
        if limit == 0 || text.trim().is_empty() {
            return Ok(Vec::new());
        }
        let phrase = format!("\"{}\"", text.trim().replace('"', "\"\""));
        self.0.read_tx(|db| {
            let mut source = db.prepare("SELECT s.id FROM memory_source_fts f JOIN memory_source s ON s.rowid = f.rowid WHERE memory_source_fts MATCH ?1 ORDER BY f.rank, s.id LIMIT ?2")?;
            let mut hits: Vec<_> = source.query_map(params![phrase, limit], |r| Ok(SlotSearchHit::Source { id: r.get(0)? }))?.collect::<rusqlite::Result<_>>()?;
            let mut slots = db.prepare("SELECT c.entity, c.name, c.type_id, c.seq, e.source FROM memory_slot_fts f JOIN memory_slot c ON c.rowid = f.rowid JOIN memory_event e ON e.seq = c.seq WHERE memory_slot_fts MATCH ?1 ORDER BY f.rank, c.entity, c.name LIMIT ?2")?;
            let mut rows = slots.query(params![phrase, limit])?;
            while let Some(row) = rows.next()? {
                hits.push(SlotSearchHit::Slot { entity: EntityId(row.get(0)?), name: slot_name(row.get(1)?)?, type_id: SlotTypeId(row.get(2)?), event: row.get(3)?, source: row.get(4)? });
            }
            Ok(hits)
        })
    }

    /// Event provenance for current aliases, ordered by ascending event ID.
    pub fn slot_history(
        &self,
        id: &EntityId,
        after: EventId,
        limit: u32,
    ) -> Result<Vec<SlotEvent>> {
        self.0.read_tx(|db| {
            let root = projection::canonical(db, id)?.unwrap_or_else(|| id.clone());
            let mut stmt = db.prepare("SELECT e.seq, e.source, e.at, e.change, e.run, e.activation, e.changes FROM (
                SELECT DISTINCT i.seq FROM (SELECT id FROM memory_entity WHERE canonical = ?1 UNION SELECT ?1) aliases
                CROSS JOIN memory_event_entity i ON i.entity = aliases.id WHERE i.seq > ?2
                ORDER BY i.seq LIMIT ?3) ids CROSS JOIN memory_event e ON e.seq = ids.seq ORDER BY e.seq")?;
            let mut rows = stmt.query(params![root.0, after, limit])?;
            let mut events = Vec::new();
            while let Some(row) = rows.next()? { events.push(event_row(row)?); }
            Ok(events)
        })
    }

    /// Get an event directly, for example from SlotEntry.event or a write receipt.
    pub fn slot_event(&self, id: EventId) -> Result<Option<SlotEvent>> {
        self.0.read_tx(|db| {
            let mut stmt = db.prepare("SELECT seq, source, at, change, run, activation, changes FROM memory_event WHERE seq = ?1")?;
            stmt.query([id])?.next()?.map(event_row).transpose()
        })
    }
}

pub(crate) fn event_row(row: &rusqlite::Row<'_>) -> Result<SlotEvent> {
    let invocation = match row.get::<_, Option<String>>(4)? {
        Some(run) => Some(InvocationRef {
            run: RunId(run),
            invocation: InvocationId(row.get(5)?),
        }),
        None => None,
    };
    Ok(SlotEvent {
        id: row.get(0)?,
        source: row.get(1)?,
        at: row.get(2)?,
        kind: serde_json::from_str(&row.get::<_, String>(3)?)?,
        invocation,
        changes: serde_json::from_str(&row.get::<_, String>(6)?)?,
    })
}

type Versions = BTreeMap<(EntityId, SlotName), SlotVersion>;

pub(crate) fn versions(
    db: &Connection,
    ids: &[String],
    name: Option<&SlotName>,
) -> Result<Versions> {
    let mut roots = BTreeSet::new();
    for id in ids {
        if let Some(root) = projection::canonical(db, &EntityId(id.clone()))? {
            roots.insert(root);
        }
    }
    let mut result = BTreeMap::new();
    let mut stmt = if name.is_some() {
        db.prepare(
            "SELECT name, type_id, data, seq FROM memory_slot WHERE entity = ?1 AND name = ?2",
        )?
    } else {
        db.prepare("SELECT name, type_id, data, seq FROM memory_slot WHERE entity = ?1")?
    };
    for id in roots {
        let mut rows = match name {
            Some(name) => stmt.query(params![id.0, name.as_str()])?,
            None => stmt.query([&id.0])?,
        };
        while let Some(row) = rows.next()? {
            result.insert(
                (id.clone(), slot_name(row.get(0)?)?),
                SlotVersion {
                    slot: Slot {
                        type_id: SlotTypeId(row.get(1)?),
                        value: serde_json::from_str(&row.get::<_, String>(2)?)?,
                    },
                    event: row.get(3)?,
                },
            );
        }
    }
    Ok(result)
}

pub(crate) fn deltas(mut before: Versions, after: Versions) -> Vec<SlotDelta> {
    let mut result = Vec::new();
    for ((entity, name), after) in after {
        let prior = before.remove(&(entity.clone(), name.clone()));
        if prior.as_ref() != Some(&after) {
            result.push(SlotDelta {
                entity,
                name,
                before: prior,
                after: Some(after),
            });
        }
    }
    for ((entity, name), before) in before {
        result.push(SlotDelta {
            entity,
            name,
            before: Some(before),
            after: None,
        });
    }
    result
}
