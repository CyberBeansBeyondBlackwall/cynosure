#![doc = include_str!("../README.md")]

mod chat_edit;
mod projection;
mod read;
mod slots;
mod structure;
mod write;

use std::{
    collections::BTreeSet,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use cynosure_base_types::{ComponentCatalog, ComponentError, SlotError};
use cynosure_contract::{
    clock::Clock,
    types::{ComponentName, EntityId},
};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};

pub use chat_edit::ChatEdit;
pub use read::MemoryReader;
pub use slots::{
    SlotDelta, SlotEntity, SlotEntry, SlotEvent, SlotFieldFilter, SlotFilter, SlotLink, SlotLookup,
    SlotSearchHit, SlotTimeFilter, SlotVersion, TimeBound, TimeComparison,
};
pub use structure::{
    ChoiceKind, CurationChoice, Curator, OpenQuestion, ProposalWriter, QuestionAnswer,
    QuestionKind, register_structure_components,
};
pub use write::{FlowSlotWriter, SlotEventKind};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("SQLite memory: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("memory JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Component(#[from] ComponentError),
    #[error("{0}")]
    Slot(#[from] SlotError),
    #[error("invalid memory operation: {0}")]
    Invalid(&'static str),
    #[error("cannot start memory worker: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("memory worker stopped")]
    WorkerStopped,
    #[error("memory database mutex poisoned")]
    Poisoned,
}

pub type Result<T> = std::result::Result<T, Error>;
pub type EventId = i64;

/// Trusted host capability for one user's database. Give the executor only a
/// [`FlowWriter`] and read tools only a [`MemoryReader`].
pub struct MemoryStore {
    db: Mutex<Connection>,
    catalog: ComponentCatalog,
    flow_components: BTreeSet<ComponentName>,
    structure_enabled: bool,
    clock: Option<Arc<dyn Clock>>,
    reservation_id: Option<fn(&str, &str) -> EntityId>,
}

fn connect(path: &Path, create: bool) -> Result<Connection> {
    if !path.is_absolute() {
        return Err(Error::Invalid("expected an absolute user database path"));
    }
    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE;
    if create {
        flags |= OpenFlags::SQLITE_OPEN_CREATE;
    }
    let db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.pragma_update(None, "foreign_keys", true)?;
    db.pragma_update(None, "synchronous", "EXTRA")?;
    Ok(db)
}

impl MemoryStore {
    /// Use the same host-selected path as SqliteJournal. Freeze both the
    /// component schemas and the explicit ordinary-write allowlist on disk.
    pub fn open(
        path: impl AsRef<Path>,
        catalog: ComponentCatalog,
        flow_components: BTreeSet<ComponentName>,
    ) -> Result<Self> {
        Self::open_inner(path.as_ref(), catalog, flow_components, None, None)
    }

    /// Open with the same host clock used by the executor.
    pub fn open_with_clock(
        path: impl AsRef<Path>,
        catalog: ComponentCatalog,
        flow_components: BTreeSet<ComponentName>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self> {
        Self::open_inner(path.as_ref(), catalog, flow_components, Some(clock), None)
    }

    /// Permit the exact previous catalog, which omitted one trusted-only component.
    /// All prior definitions and the flow allowlist must still match.
    pub fn open_with_added_component(
        path: impl AsRef<Path>,
        catalog: ComponentCatalog,
        flow_components: BTreeSet<ComponentName>,
        clock: Arc<dyn Clock>,
        name: &str,
    ) -> Result<Self> {
        catalog.description(name)?;
        if flow_components.contains(name) {
            return Err(Error::Invalid("added component must be trusted-only"));
        }
        let previous = serde_json::to_string(&(
            catalog
                .descriptions()
                .filter(|desc| desc.name != name)
                .collect::<Vec<_>>(),
            &flow_components,
        ))?;
        Self::open_inner(
            path.as_ref(),
            catalog,
            flow_components,
            Some(clock),
            Some(previous),
        )
    }

    /// Provide stable identities for trusted reservations in a disposable replay database.
    pub fn with_reservation_ids(mut self, identify: fn(&str, &str) -> EntityId) -> Self {
        self.reservation_id = Some(identify);
        self
    }

    fn open_inner(
        path: &Path,
        catalog: ComponentCatalog,
        flow_components: BTreeSet<ComponentName>,
        clock: Option<Arc<dyn Clock>>,
        previous: Option<String>,
    ) -> Result<Self> {
        for name in &flow_components {
            catalog.description(name)?;
        }
        let structure_enabled = structure::check_setup(&catalog, &flow_components)?;
        let config =
            serde_json::to_string(&(catalog.descriptions().collect::<Vec<_>>(), &flow_components))?;
        let mut db = connect(path, true)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        reject_legacy(&tx)?;
        tx.execute_batch(include_str!("schema.sql"))?;
        tx.execute(
            "INSERT INTO memory_setup VALUES (1, ?1) ON CONFLICT DO NOTHING",
            [&config],
        )?;
        let stored: String = tx.query_row(
            "SELECT config FROM memory_setup WHERE singleton = 1",
            [],
            |r| r.get(0),
        )?;
        if stored != config {
            if previous.as_deref() != Some(stored.as_str()) {
                return Err(Error::Invalid(
                    "catalog or flow allowlist differs from database setup",
                ));
            }
            tx.execute(
                "UPDATE memory_setup SET config=?1 WHERE singleton=1",
                [&config],
            )?;
        }
        tx.commit()?;
        Ok(Self {
            db: Mutex::new(db),
            catalog,
            flow_components,
            structure_enabled,
            clock,
            reservation_id: None,
        })
    }

    fn write_tx<T>(&self, op: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut db = self.db.lock().map_err(|_| Error::Poisoned)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = op(&tx)?;
        tx.commit()?;
        Ok(value)
    }

    fn read_tx<T>(&self, op: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut db = self.db.lock().map_err(|_| Error::Poisoned)?;
        let tx = db.transaction()?;
        let value = op(&tx)?;
        tx.commit()?;
        Ok(value)
    }
}

/// Rebuild only the memory projection and search indexes of an initialized database.
/// No catalog is needed: replay consumes already validated event records.
pub fn rebuild(path: impl AsRef<Path>) -> Result<()> {
    let mut db = connect(path.as_ref(), false)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    reject_legacy(&tx)?;
    projection::rebuild(&tx)?;
    tx.commit()?;
    Ok(())
}

fn reject_legacy(db: &Connection) -> Result<()> {
    if db.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'memory_component')", [], |r| r.get::<_, bool>(0))? {
        return Err(Error::Invalid("old memory schema; use a fresh database"));
    }
    Ok(())
}
