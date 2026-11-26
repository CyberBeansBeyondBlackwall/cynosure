#![allow(dead_code)]

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use cynosure_base_types::ComponentCatalog;
use cynosure_contract::{
    slot::{Slot, SlotChange, SlotSelector, SlotWriteReceipt},
    types::{EntityId, Value},
};
use cynosure_memory_store::{EventId, MemoryStore};

pub fn scratch() -> tempfile::TempDir {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tmp");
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

pub fn contact(email: &str) -> Value {
    Value::Record([("email".into(), Value::Text(email.into()))].into())
}

pub fn reserve(store: &MemoryStore, key: &str) -> EntityId {
    store.reserve_entity("test-fixture", key).unwrap()
}

pub fn create(store: &MemoryStore, source: &str) -> (EntityId, EventId) {
    let SlotWriteReceipt::Created { entity, event } = store
        .apply_trusted_slot(source, SlotChange::Create {})
        .unwrap()
    else {
        panic!("expected entity creation receipt")
    };
    (entity, event)
}

pub fn selector(name: &str, type_id: &str) -> SlotSelector {
    SlotSelector {
        name: Some(name.try_into().unwrap()),
        type_id: type_id.into(),
    }
}

pub fn set_slot(entity: &EntityId, name: &str, type_id: &str, value: Value) -> SlotChange {
    SlotChange::Set {
        entity: entity.clone(),
        name: name.try_into().unwrap(),
        slot: Slot {
            type_id: type_id.into(),
            value,
        },
    }
}

pub fn remove_slot(entity: &EntityId, name: &str, type_id: &str) -> SlotChange {
    SlotChange::Remove {
        entity: entity.clone(),
        name: name.try_into().unwrap(),
        type_id: type_id.into(),
    }
}

pub fn written(receipt: SlotWriteReceipt) -> EventId {
    let SlotWriteReceipt::Written { event } = receipt else {
        panic!("expected slot write receipt")
    };
    event
}

pub fn set(
    store: &MemoryStore,
    source: &str,
    entity: &EntityId,
    name: &str,
    type_id: &str,
    value: Value,
) -> EventId {
    written(
        store
            .apply_trusted_slot(source, set_slot(entity, name, type_id, value))
            .unwrap(),
    )
}
