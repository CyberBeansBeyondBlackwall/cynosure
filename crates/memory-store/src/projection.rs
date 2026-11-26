use cynosure_contract::types::{Bindings, EntityId, Value};
use rusqlite::{Connection, OptionalExtension, params};

use crate::{Error, EventId, EventKind, Result, structure};

pub(crate) fn canonical(db: &Connection, entity: &EntityId) -> Result<Option<EntityId>> {
    Ok(db
        .query_row(
            "SELECT canonical FROM memory_entity WHERE id = ?1",
            [&entity.0],
            |r| r.get(0).map(EntityId),
        )
        .optional()?)
}

pub(crate) fn require_entity(db: &Connection, entity: &EntityId) -> Result<EntityId> {
    canonical(db, entity)?.ok_or(Error::Invalid("unknown entity"))
}

pub(crate) fn apply(db: &Connection, seq: EventId, event: &EventKind) -> Result<()> {
    match event {
        EventKind::Set {
            entity,
            component,
            data,
        } => {
            db.execute(
                "INSERT INTO memory_entity VALUES (?1, ?1) ON CONFLICT DO NOTHING",
                [&entity.0],
            )?;
            set(db, seq, &require_entity(db, entity)?, component, data)?;
        }
        EventKind::Remove { entity, component } => {
            let root = require_entity(db, entity)?;
            db.execute(
                "DELETE FROM memory_component WHERE entity = ?1 AND kind = ?2",
                params![root.0, component],
            )?;
        }
        EventKind::Merge { from, into } | EventKind::MergeTag { from, into } => {
            let from = require_entity(db, from)?;
            let into = require_entity(db, into)?;
            if from != into {
                structure::merge_marks(db, &from, &into)?;
                // The destination's component wins as a whole; the original
                // source component and provenance remain in the ledger.
                db.execute("DELETE FROM memory_component AS c WHERE entity = ?1 AND EXISTS (SELECT 1 FROM memory_component WHERE entity = ?2 AND kind = c.kind)", params![from.0, into.0])?;
                db.execute(
                    "UPDATE memory_component SET entity = ?2 WHERE entity = ?1",
                    params![from.0, into.0],
                )?;
                db.execute(
                    "UPDATE memory_entity SET canonical = ?2 WHERE canonical = ?1",
                    params![from.0, into.0],
                )?;
            }
        }
        EventKind::AddTag { entity, tag } => {
            let root = require_entity(db, entity)?;
            let mut tags = structure::marks(db, &root)?.map_or_else(Vec::new, |(_, tags)| tags);
            tags.push(tag.clone());
            set(
                db,
                seq,
                &root,
                structure::MARKS,
                &structure::mark_data(tags),
            )?;
        }
        EventKind::UndoMerge { .. } => return Err(Error::Invalid("undo must use scoped replay")),
    }
    Ok(())
}

pub(crate) fn set(
    db: &Connection,
    seq: EventId,
    entity: &EntityId,
    component: &str,
    data: &Bindings,
) -> Result<()> {
    let (mut texts, mut links) = (Vec::new(), Vec::new());
    for (field, value) in data {
        visit(value, &mut |value| match value {
            Value::Text(text) => texts.push(text.as_str()),
            Value::EntityRef(target) => links.push((field, target)),
            _ => {}
        });
    }
    db.execute(
        "DELETE FROM memory_component WHERE entity = ?1 AND kind = ?2",
        params![entity.0, component],
    )?;
    let rowid = db.query_row(
        "INSERT INTO memory_component(entity, kind, data, seq, body) VALUES (?1, ?2, ?3, ?4, ?5) RETURNING rowid",
        params![entity.0, component, serde_json::to_string(data)?, seq, texts.join("\n")], |r| r.get::<_, i64>(0),
    )?;
    let mut stmt =
        db.prepare_cached("INSERT INTO memory_link VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING")?;
    for (field, target) in links {
        stmt.execute(params![rowid, field, target.0])?;
    }
    Ok(())
}

fn visit<'a>(value: &'a Value, f: &mut impl FnMut(&'a Value)) {
    match value {
        Value::Record(values) => values.values().for_each(|value| visit(value, f)),
        Value::Tuple(values) | Value::List(values) => {
            values.iter().for_each(|value| visit(value, f))
        }
        Value::Optional(Some(value))
        | Value::Sum {
            payload: Some(value),
            ..
        } => visit(value, f),
        leaf => f(leaf),
    }
}

pub(crate) fn scoped_replay(db: &Connection, from: &EntityId, undo: EventId) -> Result<()> {
    // Follow the edges that were active just before this undo. Already
    // disabled edges and mere references cannot affect this replay.
    db.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS memory_scope (id TEXT PRIMARY KEY) WITHOUT ROWID;",
    )?;
    db.execute(
        "WITH RECURSIVE affected(id) AS (
        VALUES (?1)
        UNION SELECT m.into_id FROM affected a CROSS JOIN memory_merge m ON m.from_id = a.id
        WHERE m.seq = ?2 OR NOT EXISTS (SELECT 1 FROM memory_event u WHERE u.undo_of = m.seq)
        UNION SELECT m.from_id FROM affected a CROSS JOIN memory_merge m ON m.into_id = a.id
        WHERE m.seq = ?2 OR NOT EXISTS (SELECT 1 FROM memory_event u WHERE u.undo_of = m.seq)
    ) INSERT INTO memory_scope SELECT id FROM affected",
        params![from.0, undo],
    )?;
    db.execute_batch(
        "DELETE FROM memory_component WHERE entity IN (SELECT id FROM memory_scope);
        DELETE FROM memory_entity WHERE id IN (SELECT id FROM memory_scope);",
    )?;
    replay(
        db,
        "SELECT DISTINCT i.seq FROM memory_scope s CROSS JOIN memory_event_entity i ON i.entity = s.id",
    )?;
    db.execute_batch("DELETE FROM memory_scope;")?;
    Ok(())
}

fn replay(db: &Connection, sequence_query: &str) -> Result<()> {
    let sql = format!("SELECT e.seq, e.change FROM ({sequence_query}) i
        CROSS JOIN memory_event e ON e.seq = i.seq
        WHERE e.undo_of IS NULL AND NOT EXISTS (SELECT 1 FROM memory_event u WHERE u.undo_of = e.seq)
        ORDER BY e.seq");
    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let change: String = row.get(1)?;
        apply(db, row.get(0)?, &serde_json::from_str(&change)?)?;
    }
    Ok(())
}

pub(crate) fn rebuild(db: &Connection) -> Result<()> {
    db.execute_batch(
        "DELETE FROM memory_component;
        DELETE FROM memory_component_fts;
        DELETE FROM memory_entity;
        DELETE FROM memory_source_fts;
        INSERT INTO memory_source_fts(rowid, body) SELECT rowid, body FROM memory_source;",
    )?;
    replay(db, "SELECT seq FROM memory_event")
}
