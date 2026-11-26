use std::{
    sync::{Arc, mpsc},
    thread,
};

use cynosure_contract::{
    ContractFuture,
    channel::InvocationRef,
    memory::{MemoryChange, MemoryWrite, MemoryWriter},
    types::{Bindings, ComponentName, EntityId},
};
use futures_channel::oneshot;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{Error, EventId, MemoryStore, Result, projection};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum EventKind {
    Set {
        entity: EntityId,
        component: ComponentName,
        data: Bindings,
    },
    Remove {
        entity: EntityId,
        component: ComponentName,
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

/// Trusted host changes use the same ledger. The host must authorize the
/// operation (e.g. from a user decision) before calling the store.
pub type TrustedChange = EventKind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub id: EventId,
    pub source: String,
    pub at: String,
    pub kind: EventKind,
    pub invocation: Option<InvocationRef>,
}

struct Job {
    invocation: InvocationRef,
    request: MemoryWrite,
    reply: oneshot::Sender<Result<EventId>>,
}

/// Ordinary-write capability for the executor. SQLite work runs on a dedicated
/// thread. Dropping the future after enqueueing does not cancel the transaction.
#[derive(Clone)]
pub struct FlowWriter(mpsc::Sender<Job>);

impl MemoryWriter for FlowWriter {
    fn write(
        &self,
        invocation: InvocationRef,
        request: MemoryWrite,
    ) -> ContractFuture<'_, EventId> {
        Box::pin(async move {
            let (reply, receiver) = oneshot::channel();
            self.0
                .send(Job {
                    invocation,
                    request,
                    reply,
                })
                .map_err(|_| Error::WorkerStopped)?;
            Ok(receiver.await.map_err(|_| Error::WorkerStopped)??)
        })
    }
}

impl MemoryStore {
    pub fn flow_writer(self: &Arc<Self>) -> Result<FlowWriter> {
        let (send, receive) = mpsc::channel::<Job>();
        let store = self.clone();
        thread::Builder::new()
            .name("sqlite-memory".into())
            .spawn(move || {
                for job in receive {
                    let _ = job
                        .reply
                        .send(store.apply_flow(&job.invocation, job.request));
                }
            })?;
        Ok(FlowWriter(send))
    }

    /// Insert an immutable full source text. An exact duplicate is safe on retry.
    pub fn put_source(&self, id: &str, body: &str) -> Result<()> {
        if id.is_empty() {
            return Err(Error::Invalid("empty source ID"));
        }
        self.write_tx(|db| {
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
        })
    }

    pub fn apply_trusted(&self, source: &str, change: TrustedChange) -> Result<EventId> {
        self.write_tx(|db| {
            self.check_generic(db, &change)?;
            self.append(db, source, &change, None)
        })
    }

    fn apply_flow(&self, invocation: &InvocationRef, request: MemoryWrite) -> Result<EventId> {
        self.write_tx(|db| {
            let event = match request.change {
                MemoryChange::Set { entity, component, schema, data } => {
                    self.check_flow_component(&component)?;
                    if self.catalog.description(&component)?.fields != schema {
                        return Err(Error::Invalid("flow set schema differs from registered component"));
                    }
                    EventKind::Set { entity, component, data }
                }
                MemoryChange::Remove { entity, component } => {
                    self.check_flow_component(&component)?;
                    EventKind::Remove { entity, component }
                }
                MemoryChange::Merge { from, into } => EventKind::Merge { from, into },
            };
            let prior = db.query_row("SELECT seq, source, change FROM memory_event WHERE run = ?1 AND activation = ?2",
                params![invocation.run.0, invocation.invocation.0], |r| Ok((r.get(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))).optional()?;
            if let Some((seq, source, change)) = prior {
                if source == request.source && serde_json::from_str::<EventKind>(&change)? == event {
                    return Ok(seq);
                }
                return Err(Error::Invalid("invocation already used with a different memory write"));
            }
            self.check_generic(db, &event)?;
            self.append(db, &request.source, &event, Some(invocation))
        })
    }

    fn check_flow_component(&self, component: &str) -> Result<()> {
        self.catalog.description(component)?;
        if !self.flow_components.contains(component) {
            return Err(Error::Invalid("component requires a trusted writer"));
        }
        Ok(())
    }

    pub(crate) fn append(
        &self,
        db: &Connection,
        source: &str,
        change: &EventKind,
        invocation: Option<&InvocationRef>,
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
            EventKind::Set {
                entity,
                component,
                data,
            } => {
                if entity.0.is_empty() {
                    return Err(Error::Invalid("empty entity ID"));
                }
                self.catalog.validate_component(component, data)?;
                if !self.flow_components.contains(component) {
                    protected = Some(entity);
                }
                affected.push(entity.0.clone());
            }
            EventKind::Remove { entity, component } => {
                self.catalog.description(component)?;
                projection::require_entity(db, entity)?;
                affected.push(entity.0.clone());
            }
            EventKind::Merge { from, into } | EventKind::MergeTag { from, into } => {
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
            EventKind::AddTag { entity, .. } => affected.push(entity.0.clone()),
            EventKind::UndoMerge { merge } => {
                let (from, into) = db.query_row(
                    "SELECT from_id, into_id FROM memory_merge WHERE seq = ?1 AND NOT EXISTS (SELECT 1 FROM memory_event WHERE undo_of = ?1)",
                    [merge], |r| Ok((r.get(0)?, r.get(1)?))).optional()?
                    .ok_or(Error::Invalid("merge is unknown or already undone"))?;
                undo_of = Some(*merge);
                if self.structure_enabled {
                    // Invalidate choices on every member of the pre-undo
                    // identity, including aliases that split away. Undo
                    // rows are excluded from the scoped replay itself.
                    let mut stmt = db.prepare("SELECT id FROM memory_entity WHERE canonical IN (SELECT canonical FROM memory_entity WHERE id IN (?1, ?2))")?;
                    affected = stmt
                        .query_map(params![&from, &into], |r| r.get(0))?
                        .collect::<rusqlite::Result<_>>()?;
                    affected.retain(|id| id != &from);
                    affected.insert(0, from);
                } else {
                    affected.extend([from, into]);
                }
            }
        }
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
        let seq = db.query_row("INSERT INTO memory_event(source, change, undo_of, run, activation, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6) RETURNING seq",
            params![source, serde_json::to_string(change)?, undo_of, invocation.map(|i| &i.run.0), invocation.map(|i| &i.invocation.0), at], |r| r.get(0))?;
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
            projection::scoped_replay(db, &EntityId(affected.remove(0)), merge)?;
        } else {
            projection::apply(db, seq, change)?;
        }
        Ok(seq)
    }
}
