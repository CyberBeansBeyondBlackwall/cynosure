use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use cynosure_contract::types::Value;
use rusqlite::{Connection, OptionalExtension};

use crate::{Error, MemoryStore, Result, projection};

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
