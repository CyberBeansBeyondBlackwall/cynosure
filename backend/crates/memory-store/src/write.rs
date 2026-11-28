use std::{
    sync::{Arc, mpsc},
    thread,
};

use cynosure_contract::{
    ContractFuture,
    channel::InvocationRef,
    slot::{Slot, SlotChange, SlotName, SlotTypeId, SlotWrite, SlotWriteReceipt, SlotWriter},
    types::{Bindings, EntityId, Value},
};
use futures_channel::oneshot;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{Error, EventId, MemoryStore, Result, projection};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum SlotEventKind {
    Create {
        entity: EntityId,
    },
    Set {
        entity: EntityId,
        name: SlotName,
        slot: Slot,
    },
    Remove {
        entity: EntityId,
        name: SlotName,
        type_id: SlotTypeId,
    },
    Merge {
        from: EntityId,
        into: EntityId,
    },
    MergeTag {
        from: EntityId,
        into: EntityId,
    },
    AddTag {
        entity: EntityId,
        tag: EntityId,
    },
    UndoMerge {
        merge: EventId,
    },
}

pub(crate) fn put_source(db: &Connection, id: &str, body: &str) -> Result<()> {
    if id.is_empty() {
        return Err(Error::Invalid("empty source ID"));
    }
    db.execute(
        "INSERT INTO memory_source(id, body) VALUES (?1, ?2) ON CONFLICT(id) DO NOTHING",
        params![id, body],
    )?;
    let same: bool = db.query_row(
        "SELECT body = ?2 FROM memory_source WHERE id = ?1",
        params![id, body],
        |r| r.get(0),
    )?;
    if !same {
        return Err(Error::Invalid("source ID already has different text"));
    }
    Ok(())
}

impl MemoryStore {
    /// Insert an immutable full source text. An exact duplicate is safe on retry.
    pub fn put_source(&self, id: &str, body: &str) -> Result<()> {
        self.write_tx(|db| put_source(db, id, body))
    }

    pub(crate) fn append(
        &self,
        db: &Connection,
        source: &str,
        change: &SlotEventKind,
        invocation: Option<(&InvocationRef, &str)>,
    ) -> Result<EventId> {
        if !db.query_row(
            "SELECT EXISTS (SELECT 1 FROM memory_source WHERE id = ?1)",
            [source],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(Error::Invalid("unknown source"));
        }
        let mut endpoints = None;
        let mut undo_of = None;
        let mut protected = None;
        let mut affected = Vec::with_capacity(2);
        match change {
            SlotEventKind::Create { entity } => affected.push(entity.0.clone()),
            SlotEventKind::Set { entity, slot, .. } => {
                self.catalog.validate_slot(slot)?;
                if !self.is_flow_type(&slot.type_id) {
                    protected = Some(entity);
                }
                affected.push(entity.0.clone());
            }
            SlotEventKind::Remove { entity, .. } => affected.push(entity.0.clone()),
            SlotEventKind::Merge { from, into } | SlotEventKind::MergeTag { from, into } => {
                let from_root = projection::require_entity(db, from)?;
                let into_root = projection::require_entity(db, into)?;
                if from_root == into_root {
                    return Err(Error::Invalid("entities already share an identity"));
                }
                if invocation.is_some() && db.query_row(
                    "SELECT EXISTS (SELECT 1 FROM memory_entity e JOIN memory_protected_identity p ON p.entity = e.id WHERE e.canonical IN (?1, ?2))",
                    params![from_root.0, into_root.0], |r| r.get::<_, bool>(0))? {
                    return Err(Error::Invalid("merge of a protected identity requires a trusted writer"));
                }
                endpoints = Some((from, into));
                affected.extend([from.0.clone(), into.0.clone()]);
            }
            SlotEventKind::AddTag { entity, .. } => affected.push(entity.0.clone()),
            SlotEventKind::UndoMerge { merge } => {
                let (from, into): (String, String) = db.query_row(
                    "SELECT from_id, into_id FROM memory_merge WHERE seq = ?1 AND NOT EXISTS (SELECT 1 FROM memory_event WHERE undo_of = ?1)",
                    [merge], |r| Ok((r.get(0)?, r.get(1)?))).optional()?
                    .ok_or(Error::Invalid("merge is unknown or already undone"))?;
                undo_of = Some(*merge);
                // Invalidate choices on every member of the pre-undo
                // identity, including aliases that split away. Undo
                // rows are excluded from the scoped replay itself.
                let mut stmt = db.prepare("SELECT id FROM memory_entity WHERE canonical IN (SELECT canonical FROM memory_entity WHERE id IN (?1, ?2))")?;
                affected = stmt
                    .query_map(params![&from, &into], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                affected.retain(|id| id != &from);
                affected.insert(0, from);
            }
        }
        let capture_name = match change {
            SlotEventKind::Set { name, .. } | SlotEventKind::Remove { name, .. } => {
                Some(name.clone())
            }
            SlotEventKind::AddTag { .. } => Some(name(crate::structure::MARKS)?),
            _ => None,
        };
        let before = crate::slots::versions(db, &affected, capture_name.as_ref())?;
        use time::{OffsetDateTime, format_description::well_known::Rfc3339};
        let now = if let Some(clock) = &self.clock {
            OffsetDateTime::from_unix_timestamp_nanos(i128::from(clock.now_ms()) * 1_000_000)
                .map_err(|_| Error::Invalid("clock out of range"))?
        } else {
            OffsetDateTime::now_utc()
        };
        let at = now
            .format(&Rfc3339)
            .map_err(|_| Error::Invalid("clock out of range"))?;
        let seq = db.query_row("INSERT INTO memory_event(source, change, undo_of, run, activation, at, request) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) RETURNING seq",
            params![source, serde_json::to_string(change)?, undo_of, invocation.map(|(i, _)| &i.run.0), invocation.map(|(i, _)| &i.invocation.0), at, invocation.map(|(_, r)| r)], |r| r.get(0))?;
        for entity in &affected {
            db.execute(
                "INSERT INTO memory_event_entity VALUES (?1, ?2)",
                params![entity, seq],
            )?;
        }
        if let Some(entity) = protected {
            db.execute(
                "INSERT INTO memory_protected_identity VALUES (?1, ?2) ON CONFLICT DO NOTHING",
                params![entity.0, seq],
            )?;
        }
        if let Some((from, into)) = endpoints {
            db.execute(
                "INSERT INTO memory_merge VALUES (?1, ?2, ?3)",
                params![seq, from.0, into.0],
            )?;
        }
        if let Some(merge) = undo_of {
            projection::scoped_replay(db, &EntityId(affected[0].clone()), merge)?;
        } else {
            projection::apply(db, seq, change)?;
        }
        let after = crate::slots::versions(db, &affected, capture_name.as_ref())?;
        let changes = crate::slots::deltas(before, after);
        db.execute(
            "UPDATE memory_event SET changes = ?2 WHERE seq = ?1",
            params![seq, serde_json::to_string(&changes)?],
        )?;
        Ok(seq)
    }
}

impl SlotEventKind {
    pub(crate) fn record(entity: EntityId, kind: &str, data: Bindings) -> Result<Self> {
        Ok(Self::Set {
            entity,
            name: name(kind)?,
            slot: Slot {
                type_id: kind.into(),
                value: Value::Record(data),
            },
        })
    }
}

fn name(text: &str) -> Result<SlotName> {
    text.try_into()
        .map_err(|_| Error::Invalid("blank slot name"))
}

fn prior(
    db: &Connection,
    invocation: &InvocationRef,
    request: &str,
) -> Result<Option<(EventId, SlotEventKind)>> {
    let row = db
        .query_row(
            "SELECT seq, request, change FROM memory_event WHERE run = ?1 AND activation = ?2",
            params![invocation.run.0, invocation.invocation.0],
            |r| Ok((r.get(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
        )
        .optional()?;
    row.map(|(seq, stored, change)| {
        if stored != request {
            return Err(Error::Invalid(
                "invocation already used with a different memory write",
            ));
        }
        Ok((seq, serde_json::from_str(&change)?))
    })
    .transpose()
}

struct SlotJob {
    invocation: InvocationRef,
    request: SlotWrite,
    reply: oneshot::Sender<Result<SlotWriteReceipt>>,
}

/// Ordinary named-slot write capability. Does not expose identity reservation.
#[derive(Clone)]
pub struct FlowSlotWriter(mpsc::Sender<SlotJob>);

impl SlotWriter for FlowSlotWriter {
    fn write(
        &self,
        invocation: InvocationRef,
        request: SlotWrite,
    ) -> ContractFuture<'_, SlotWriteReceipt> {
        Box::pin(async move {
            let (reply, receiver) = oneshot::channel();
            self.0
                .send(SlotJob {
                    invocation,
                    request,
                    reply,
                })
                .map_err(|_| Error::WorkerStopped)?;
            Ok(receiver.await.map_err(|_| Error::WorkerStopped)??)
        })
    }
}

fn receipt(event: EventId, kind: SlotEventKind) -> SlotWriteReceipt {
    match kind {
        SlotEventKind::Create { entity } => SlotWriteReceipt::Created { entity, event },
        _ => SlotWriteReceipt::Written { event },
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Authority {
    Ordinary,
    Trusted,
}

impl MemoryStore {
    pub fn slot_writer(self: &Arc<Self>) -> Result<FlowSlotWriter> {
        let (send, receive) = mpsc::channel::<SlotJob>();
        let store = self.clone();
        thread::Builder::new()
            .name("sqlite-slots".into())
            .spawn(move || {
                for job in receive {
                    let _ = job
                        .reply
                        .send(store.apply_slots(job.request, Some(&job.invocation)));
                }
            })?;
        Ok(FlowSlotWriter(send))
    }

    /// Stable per-database host identity. Unused reservations are not entities.
    pub fn reserve_entity(&self, namespace: &str, key: &str) -> Result<EntityId> {
        if namespace.trim().is_empty() || key.trim().is_empty() {
            return Err(Error::Invalid("blank reservation namespace or key"));
        }
        self.write_tx(|db| self.reserve_entity_on(db, namespace, key))
    }

    pub(crate) fn reserve_entity_on(
        &self,
        db: &Connection,
        namespace: &str,
        key: &str,
    ) -> Result<EntityId> {
        if let Some(id) = db
            .query_row(
                "SELECT entity FROM memory_reservation WHERE namespace = ?1 AND key = ?2",
                params![namespace, key],
                |r| r.get(0).map(EntityId),
            )
            .optional()?
        {
            return Ok(id);
        }
        let id = if let Some(identify) = self.reservation_id {
            let id = identify(namespace, key);
            if is_reserved(db, &id)? || projection::canonical(db, &id)?.is_some() {
                return Err(Error::Invalid("reservation identity already in use"));
            }
            id
        } else {
            mint(db)?
        };
        db.execute(
            "INSERT INTO memory_reservation VALUES (?1, ?2, ?3)",
            params![namespace, key, id.0],
        )?;
        Ok(id)
    }

    /// Source-backed host write. A first Set may materialize a reserved ID;
    /// structure changes still require the proposal/curation APIs.
    pub fn apply_trusted_slot(&self, source: &str, change: SlotChange) -> Result<SlotWriteReceipt> {
        self.apply_slots(
            SlotWrite {
                source: source.into(),
                change,
            },
            None,
        )
    }

    pub fn undo_merge(&self, source: &str, merge: EventId) -> Result<EventId> {
        let event = SlotEventKind::UndoMerge { merge };
        self.write_tx(|db| {
            self.validate_change(db, &event, Authority::Trusted)?;
            self.append(db, source, &event, None)
        })
    }

    fn apply_slots(
        &self,
        request: SlotWrite,
        invocation: Option<&InvocationRef>,
    ) -> Result<SlotWriteReceipt> {
        self.write_tx(|db| {
            let encoded = serde_json::to_string(&request)?;
            if let Some(invocation) = invocation
                && let Some((id, kind)) = prior(db, invocation, &encoded)?
            {
                return Ok(receipt(id, kind));
            }
            let event = match request.change {
                SlotChange::Create {} => SlotEventKind::Create { entity: mint(db)? },
                SlotChange::Set { entity, name, slot } => SlotEventKind::Set { entity, name, slot },
                SlotChange::Remove {
                    entity,
                    name,
                    type_id,
                } => SlotEventKind::Remove {
                    entity,
                    name,
                    type_id,
                },
                SlotChange::Merge { from, into } => SlotEventKind::Merge { from, into },
            };
            let authority = if invocation.is_some() {
                Authority::Ordinary
            } else {
                Authority::Trusted
            };
            self.validate_change(db, &event, authority)?;
            let id = self.append(
                db,
                &request.source,
                &event,
                invocation.map(|i| (i, encoded.as_str())),
            )?;
            Ok(receipt(id, event))
        })
    }

    fn is_flow_type(&self, ty: &SlotTypeId) -> bool {
        self.flow_components.contains(&ty.0)
            || self
                .catalog
                .slot_schema(ty)
                .is_ok_and(|schema| !matches!(schema, cynosure_contract::types::Type::Record(_)))
    }

    pub(crate) fn validate_change(
        &self,
        db: &Connection,
        event: &SlotEventKind,
        authority: Authority,
    ) -> Result<()> {
        self.check_generic(db, event)?;
        match event {
            SlotEventKind::Set { entity, name, slot } => {
                let root = projection::canonical(db, entity)?;
                if root.is_none() {
                    let allowed = match authority {
                        Authority::Ordinary => false,
                        Authority::Trusted => is_reserved(db, entity)?,
                    };
                    if !allowed {
                        return Err(Error::Invalid("unknown entity"));
                    }
                }
                let current = root
                    .map(|root| projection::slot_type(db, &root, name))
                    .transpose()?
                    .flatten();
                self.catalog.validate_slot_set(slot, current.as_ref())?;
                if authority == Authority::Ordinary && !self.is_flow_type(&slot.type_id) {
                    return Err(Error::Invalid("slot type requires a trusted writer"));
                }
                let mut refs = Vec::new();
                projection::visit(&slot.value, &mut |leaf| {
                    if let Value::EntityRef(id) = leaf {
                        refs.push(id);
                    }
                });
                for id in refs {
                    if projection::canonical(db, id)?.is_none()
                        && (authority == Authority::Ordinary || !is_reserved(db, id)?)
                    {
                        return Err(Error::Invalid("unknown entity reference"));
                    }
                }
            }
            SlotEventKind::Remove {
                entity,
                name,
                type_id,
            } => {
                let root = projection::require_entity(db, entity)?;
                let current = projection::slot_type(db, &root, name)?;
                self.catalog
                    .validate_slot_remove(type_id, current.as_ref())?;
                if authority == Authority::Ordinary && !self.is_flow_type(type_id) {
                    return Err(Error::Invalid("slot type requires a trusted writer"));
                }
            }
            _ => {}
        }
        Ok(())
    }
}

pub(crate) fn is_reserved(db: &Connection, id: &EntityId) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS (SELECT 1 FROM memory_reservation WHERE entity = ?1)",
        [&id.0],
        |r| r.get(0),
    )?)
}

pub(crate) fn mint(db: &Connection) -> Result<EntityId> {
    loop {
        let id = EntityId(uuid::Uuid::new_v4().to_string());
        if !is_reserved(db, &id)? && projection::canonical(db, &id)?.is_none() {
            return Ok(id);
        }
    }
}
