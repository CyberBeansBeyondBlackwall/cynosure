use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use cynosure_base_types::ComponentCatalog;
use cynosure_contract::types::{Bindings, EntityId, Ports, Value};
use cynosure_memory_store::{EventId, EventKind, MemoryStore};

pub fn scratch() -> tempfile::TempDir {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    std::fs::create_dir_all(&path).unwrap();
    tempfile::tempdir_in(path).unwrap()
}

pub fn open(path: &Path) -> Arc<MemoryStore> {
    Arc::new(
        MemoryStore::open(
            path,
            ComponentCatalog::starter(),
            ["Contact".into(), "Assignment".into()].into(),
        )
        .unwrap(),
    )
}

pub fn fixture() -> (tempfile::TempDir, PathBuf, Arc<MemoryStore>) {
    let temp = scratch();
    let path = temp.path().join("user-a.sqlite");
    let store = open(&path);
    store
        .put_source(
            "mail-1",
            "Synthetic mailbox: the compass arrived.\nBody continues.",
        )
        .unwrap();
    (temp, path, store)
}

pub fn id(name: &str) -> EntityId {
    EntityId(name.into())
}

pub fn contact(email: &str) -> Bindings {
    [("email".into(), Value::Text(email.into()))].into()
}

pub fn contact_schema() -> Ports {
    ComponentCatalog::starter()
        .description("Contact")
        .unwrap()
        .fields
        .clone()
}

pub fn set(
    store: &MemoryStore,
    source: &str,
    entity: &str,
    component: &str,
    data: Bindings,
) -> EventId {
    store
        .apply_trusted(
            source,
            EventKind::Set {
                entity: id(entity),
                component: component.into(),
                data,
            },
        )
        .unwrap()
}
