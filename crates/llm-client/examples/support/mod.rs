use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use cynosure_base_types::ComponentCatalog;
use cynosure_contract::{
    channel::{InvocationId, InvocationRef, RunId},
    think::{ThinkRequest, ThinkSpec},
    types::{Bindings, ComponentDescription, EntityId, Type, Value},
};
use cynosure_memory_store::{
    ChoiceKind, CurationChoice, EventKind, MemoryStore, register_structure_components,
};

pub const SENDER: &str = "i.ivanov@example.invalid";
pub const SOURCE: &str =
    "Synthetic on-call roster: Ivan Ivanov is the backend developer.\nRoster revision 7.";

pub fn id(s: &str) -> EntityId {
    EntityId(s.into())
}
pub fn text(s: &str) -> Value {
    Value::Text(s.into())
}

pub fn fixture(with_tags: bool) -> (tempfile::TempDir, PathBuf, Arc<MemoryStore>) {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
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
    set(
        &store,
        "ivan",
        "Contact",
        [("email".into(), text(SENDER))].into(),
    );
    set(
        &store,
        "ivan",
        "Profile",
        [
            ("name".into(), text("Ivan Ivanov")),
            ("role".into(), text("backend developer")),
            ("team".into(), Value::EntityRef(id("platform"))),
        ]
        .into(),
    );
    (temp, path, store)
}

pub fn set(store: &MemoryStore, entity: &str, component: &str, data: Bindings) {
    store
        .apply_trusted(
            "roster",
            EventKind::Set {
                entity: id(entity),
                component: component.into(),
                data,
            },
        )
        .unwrap();
}

pub fn request() -> ThinkRequest {
    ThinkRequest {
        invocation: InvocationRef { run: RunId("synthetic-run".into()), invocation: InvocationId("synthetic-invocation".into()) },
        spec: ThinkSpec {
            task: "Use memory tools to find a Contact whose email equals the sender, then check their Profile against the email context. Return match, new, or unclear as status, the matched ID or null, and evidence-based reasons.".into(),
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
