use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use cynosure_base_types::ComponentCatalog;
use cynosure_contract::{
    channel::{InvocationId, InvocationRef, RunId},
    slot::{Slot, SlotChange},
    think::{ThinkRequest, ThinkSpec},
    types::{ComponentDescription, EntityId, Type, Value},
};
use cynosure_memory_store::{
    ChoiceKind, CurationChoice, MemoryStore, register_structure_components,
};

pub const SENDER: &str = "i.ivanov@example.invalid";
pub const SOURCE: &str =
    "Synthetic on-call roster: Ivan Ivanov is the backend developer.\nRoster revision 7.";

pub fn reserve(store: &MemoryStore, key: &str) -> EntityId {
    store.reserve_entity("think-fixture", key).unwrap()
}
pub fn text(s: &str) -> Value {
    Value::Text(s.into())
}

pub fn fixture(
    with_tags: bool,
) -> (
    tempfile::TempDir,
    PathBuf,
    Arc<MemoryStore>,
    EntityId,
    EntityId,
) {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tmp");
    std::fs::create_dir_all(&scratch).unwrap();
    let temp = tempfile::tempdir_in(scratch).unwrap();
    let path = temp.path().join("synthetic-user.sqlite");
    let mut catalog = ComponentCatalog::starter();
    catalog
        .register(ComponentDescription {
            name: "Profile".into(),
            fields: [
                ("name".into(), Type::Text),
                ("role".into(), Type::Text),
                ("team".into(), Type::EntityRef),
            ]
            .into(),
        })
        .unwrap();
    if with_tags {
        register_structure_components(&mut catalog).unwrap();
    }
    let store = Arc::new(MemoryStore::open(&path, catalog, Default::default()).unwrap());
    store.put_source("roster", SOURCE).unwrap();
    let ivan = reserve(&store, "ivan");
    let platform = reserve(&store, "platform");
    set(&store, &platform, "name", "Text", text("Platform"));
    set_contact(&store, &ivan, SENDER);
    set(
        &store,
        &ivan,
        "personal",
        "Contact",
        contact("personal@example.invalid"),
    );
    set(
        &store,
        &ivan,
        "profile",
        "Profile",
        Value::Record(
            [
                ("name".into(), text("Ivan Ivanov")),
                ("role".into(), text("backend developer")),
                ("team".into(), Value::EntityRef(platform.clone())),
            ]
            .into(),
        ),
    );
    (temp, path, store, ivan, platform)
}

pub fn contact(email: &str) -> Value {
    Value::Record([("email".into(), text(email))].into())
}

pub fn set_contact(store: &MemoryStore, entity: &EntityId, email: &str) {
    set(store, entity, "corporate", "Contact", contact(email));
}

pub fn set(store: &MemoryStore, entity: &EntityId, name: &str, type_id: &str, value: Value) {
    store
        .apply_trusted_slot(
            "roster",
            SlotChange::Set {
                entity: entity.clone(),
                name: name.try_into().unwrap(),
                slot: Slot {
                    type_id: type_id.into(),
                    value,
                },
            },
        )
        .unwrap();
}

pub fn request() -> ThinkRequest {
    ThinkRequest {
        assistant_name: None,
        invocation: InvocationRef { run: RunId("synthetic-run".into()), invocation: InvocationId("synthetic-invocation".into()) },
        spec: ThinkSpec {
            effort: None,
            task: "Use memory tools to find a corporate Contact slot whose email equals the sender, then check the profile slot against the email context. Return match, new, or unclear as status, the matched ID or null, and evidence-based reasons.".into(),
            inputs: [("sender".into(), Type::Text), ("body".into(), Type::Text)].into(),
            response: Type::Record([
                ("status".into(), Type::Text),
                ("entity".into(), Type::Optional(Box::new(Type::Text))),
                ("reasons".into(), Type::List(Box::new(Type::Text))),
            ].into()),
        },
        inputs: [("sender".into(), text(SENDER)), ("body".into(), text("Synthetic email: The backend is down; I am looking at the outage."))].into(),
    }
}

pub fn approve_choice(store: &Arc<MemoryStore>, tag: &EntityId) -> CurationChoice {
    store
        .reader()
        .open_questions(0, 10)
        .unwrap()
        .into_iter()
        .find(|question| &question.id == tag)
        .unwrap()
        .choices
        .into_iter()
        .find(|choice| choice.kind() == ChoiceKind::ApproveTag)
        .unwrap()
}
