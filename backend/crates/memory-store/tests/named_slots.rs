use std::{collections::BTreeSet, path::Path, sync::Arc};

use cynosure_base_types::ComponentCatalog;
use cynosure_contract::{
    channel::{InvocationId, InvocationRef, RunId},
    slot::{
        Slot, SlotChange, SlotName, SlotReadSpec, SlotSelector, SlotWrite, SlotWriteReceipt,
        SlotWriter,
    },
    types::{ComponentDescription, EntityId, Type, Value},
};
use cynosure_memory_store::{
    MemoryStore, SlotEventKind, SlotFieldFilter, SlotFilter, SlotLookup, SlotSearchHit, rebuild,
    register_structure_components,
};
use futures_executor::block_on;

fn open(path: &Path, structure: bool) -> Arc<MemoryStore> {
    let mut catalog = ComponentCatalog::default();
    for (name, fields) in [
        ("Contact", [("email".into(), Type::Text)].into()),
        (
            "Context",
            [(
                "notes".into(),
                Type::List(Box::new(Type::Tuple(vec![
                    Type::Text,
                    Type::Optional(Box::new(Type::EntityRef)),
                ]))),
            )]
            .into(),
        ),
        ("HostOnly", [("email".into(), Type::Text)].into()),
    ] {
        catalog
            .register(ComponentDescription {
                name: name.into(),
                fields,
            })
            .unwrap();
    }
    if structure {
        register_structure_components(&mut catalog).unwrap();
    }
    Arc::new(
        MemoryStore::open(
            path,
            catalog,
            BTreeSet::from(["Contact".into(), "Context".into()]),
        )
        .unwrap(),
    )
}

fn invocation(call: &str) -> InvocationRef {
    InvocationRef {
        run: RunId("run".into()),
        invocation: InvocationId(call.into()),
    }
}

fn write(writer: &impl SlotWriter, call: &str, change: SlotChange) -> SlotWriteReceipt {
    block_on(writer.write(
        invocation(call),
        SlotWrite {
            source: "evidence".into(),
            change,
        },
    ))
    .unwrap()
}

fn create(writer: &impl SlotWriter, call: &str) -> EntityId {
    let SlotWriteReceipt::Created { entity, .. } = write(writer, call, SlotChange::Create {})
    else {
        panic!("expected create receipt")
    };
    entity
}

fn set(entity: &EntityId, name: &str, ty: &str, value: Value) -> SlotChange {
    SlotChange::Set {
        entity: entity.clone(),
        name: name.try_into().unwrap(),
        slot: Slot {
            type_id: ty.into(),
            value,
        },
    }
}

fn selector(ty: &str, name: Option<&str>) -> SlotSelector {
    SlotSelector {
        type_id: ty.into(),
        name: name.map(|n| n.try_into().unwrap()),
    }
}

fn text(s: &str) -> Value {
    Value::Text(s.into())
}
fn contact(email: &str) -> Value {
    Value::Record([("email".into(), text(email))].into())
}

#[test]
fn allocations_are_durable_exactly_once_and_reservations_are_not_entities() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("slots.db");
    let store = open(&path, false);
    store
        .put_source("evidence", "same source for every event")
        .unwrap();
    store.put_source("other", "another source").unwrap();
    let writer = store.slot_writer().unwrap();
    let first = write(&writer, "first", SlotChange::Create {});
    let SlotWriteReceipt::Created { ref entity, event } = first else {
        panic!("missing entity")
    };
    assert_eq!(
        uuid::Uuid::parse_str(&entity.0).unwrap().get_version_num(),
        4
    );
    let reserved = store.reserve_entity("import", "row-1").unwrap();
    assert_ne!(reserved, store.reserve_entity("triage", "row-1").unwrap());
    let reader = store.reader();
    assert_eq!(
        reader.find_slots(&[], None, 10).unwrap(),
        vec![entity.clone()]
    );
    assert!(reader.slot_history(&reserved, 0, 10).unwrap().is_empty());
    assert!(
        reader
            .slot_entity(entity)
            .unwrap()
            .unwrap()
            .slots
            .is_empty()
    );
    for id in [&reserved, &EntityId(uuid::Uuid::new_v4().to_string())] {
        let change = set(id, "summary", "Text", text("refused"));
        assert!(
            block_on(writer.write(
                invocation("uncommitted"),
                SlotWrite {
                    source: "evidence".into(),
                    change
                }
            ))
            .is_err()
        );
        assert!(reader.slot_entity(id).unwrap().is_none());
    }
    let fake = EntityId(uuid::Uuid::new_v4().to_string());
    assert!(
        store
            .apply_trusted_slot("evidence", set(&fake, "summary", "Text", text("refused")))
            .is_err()
    );
    assert!(
        block_on(writer.write(
            invocation("uncommitted"),
            SlotWrite {
                source: "evidence".into(),
                change: set(
                    entity,
                    "link",
                    "EntityRef",
                    Value::EntityRef(reserved.clone())
                )
            }
        ))
        .is_err()
    );
    assert!(
        store
            .apply_trusted_slot(
                "missing",
                set(&reserved, "summary", "Text", text("refused"))
            )
            .is_err()
    );
    assert!(reader.slot_entity(&reserved).unwrap().is_none());
    let written = store
        .apply_trusted_slot(
            "evidence",
            set(&reserved, "summary", "Text", text("trusted")),
        )
        .unwrap();
    assert!(matches!(written, SlotWriteReceipt::Written { .. }));
    let _ = write(
        &writer,
        "uncommitted",
        set(&reserved, "summary", "Text", text("ordinary now")),
    );
    drop((reader, writer, store));
    rebuild(&path).unwrap();
    let store = open(&path, false);
    let writer = store.slot_writer().unwrap();
    assert_eq!(store.reserve_entity("import", "row-1").unwrap(), reserved);
    assert_eq!(write(&writer, "first", SlotChange::Create {}), first);
    assert!(
        block_on(writer.write(
            invocation("first"),
            SlotWrite {
                source: "other".into(),
                change: SlotChange::Create {}
            }
        ))
        .is_err()
    );
    assert_eq!(
        store.reader().slot_event(event).unwrap().unwrap().kind,
        SlotEventKind::Create {
            entity: entity.clone()
        }
    );
    assert_eq!(
        store
            .reader()
            .slot_entity(&reserved)
            .unwrap()
            .unwrap()
            .slots["summary"]
            .slot
            .value,
        text("ordinary now")
    );
}

#[test]
fn nominal_lookup_counts_and_replay_preserve_whole_slots_by_exact_name() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("slots.db");
    let store = open(&path, false);
    store.put_source("evidence", "first evidence").unwrap();
    let writer = store.slot_writer().unwrap();
    let from = create(&writer, "a");
    let into = create(&writer, "b");
    let work = contact("synthetic@work.invalid");
    let home = contact("synthetic@home.invalid");
    write(
        &writer,
        "contact1",
        set(&from, "corporate", "Contact", work.clone()),
    );
    write(
        &writer,
        "contact2",
        set(&from, "personal", "Contact", home.clone()),
    );
    write(
        &writer,
        "contact3",
        set(&into, "personal", "Text", text("destination note")),
    );
    write(
        &writer,
        "contact4",
        set(&into, "Corporate", "Text", text("case sensitive")),
    );
    let reader = store.reader();
    assert_eq!(
        reader
            .lookup_slot(&from, &selector("Contact", None))
            .unwrap(),
        SlotLookup::Ambiguous(vec![
            "corporate".try_into().unwrap(),
            "personal".try_into().unwrap()
        ])
    );
    let spec = SlotReadSpec {
        selector: selector("Contact", Some("personal")),
        value_schema: Type::Record([("email".into(), Type::Text)].into()),
    };
    assert_eq!(
        reader.read_slot(&from, &spec).unwrap(),
        Value::Optional(Some(Box::new(home.clone())))
    );
    assert!(
        reader
            .read_slot(
                &from,
                &SlotReadSpec {
                    selector: selector("Contact", None),
                    ..spec.clone()
                }
            )
            .is_err()
    );
    assert_eq!(
        reader.slot_name_counts(&"Contact".into(), 10).unwrap(),
        vec![
            ("corporate".try_into().unwrap(), 1),
            ("personal".try_into().unwrap(), 1)
        ]
    );
    assert_eq!(
        reader
            .find_slots(
                &[SlotFilter {
                    selector: selector("Contact", None),
                    value: Some(work)
                }],
                None,
                10
            )
            .unwrap(),
        vec![from.clone()]
    );
    assert!(
        block_on(writer.write(
            invocation("retag"),
            SlotWrite {
                source: "evidence".into(),
                change: set(&from, "personal", "Text", text("not permitted"))
            }
        ))
        .is_err()
    );
    assert_eq!(
        reader
            .find_slots_with_fields(
                &[],
                &[SlotFieldFilter {
                    selector: selector("Contact", Some("personal")),
                    fields: [("email".into(), text("synthetic@home.invalid"))].into()
                }],
                None,
                10
            )
            .unwrap(),
        vec![from.clone()]
    );
    let before_from = reader.slot_entity(&from).unwrap().unwrap();
    let before_into = reader.slot_entity(&into).unwrap().unwrap();
    let SlotWriteReceipt::Written { event } = write(
        &writer,
        "merge",
        SlotChange::Merge {
            from: from.clone(),
            into: into.clone(),
        },
    ) else {
        panic!("expected write")
    };
    let merged = reader.slot_entity(&from).unwrap().unwrap();
    assert_eq!(merged.id, into);
    assert_eq!(merged.slots["personal"], before_into.slots["personal"]);
    assert_eq!(merged.slots["corporate"], before_from.slots["corporate"]);
    assert!(merged.slots.contains_key("Corporate"));
    assert_eq!(
        reader.read_slot(&from, &spec).unwrap(),
        Value::Optional(None)
    );
    assert_eq!(
        reader.slot_name_counts(&"Contact".into(), 10).unwrap(),
        vec![("corporate".try_into().unwrap(), 1)]
    );
    let merge = reader.slot_event(event).unwrap().unwrap();
    assert!(merge.changes.iter().any(|d| d.entity == from
        && d.name.as_str() == "personal"
        && d.before.as_ref().unwrap().slot.value == home
        && d.after.is_none()));
    let undone = store.undo_merge("evidence", event).unwrap();
    assert_eq!(reader.slot_entity(&from).unwrap().unwrap(), before_from);
    assert_eq!(reader.slot_entity(&into).unwrap().unwrap(), before_into);
    assert!(
        reader
            .slot_event(undone)
            .unwrap()
            .unwrap()
            .changes
            .iter()
            .any(|d| d.entity == from
                && d.name.as_str() == "personal"
                && d.after.as_ref().unwrap().slot.value == home)
    );
    rebuild(&path).unwrap();
    assert_eq!(reader.slot_entity(&from).unwrap().unwrap(), before_from);
    assert_eq!(reader.slot_entity(&into).unwrap().unwrap(), before_into);
    assert_eq!(reader.slot_event(event).unwrap().unwrap(), merge);
}

#[test]
fn raw_refs_and_history_survive_aliases_while_reads_search_and_find_resolve_them() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("slots.db");
    let store = open(&path, false);
    store
        .put_source("evidence", "immutable original source")
        .unwrap();
    let writer = store.slot_writer().unwrap();
    let a = create(&writer, "a");
    let b = create(&writer, "b");
    let note = create(&writer, "note");
    let nested = |id: &EntityId| {
        Value::Record(
            [(
                "notes".into(),
                Value::List(vec![Value::Tuple(vec![
                    text("nested zebra"),
                    Value::Optional(Some(Box::new(Value::EntityRef(id.clone())))),
                ])]),
            )]
            .into(),
        )
    };
    let SlotWriteReceipt::Written { event: note_event } = write(
        &writer,
        "note content",
        set(&note, "context", "Context", nested(&a)),
    ) else {
        panic!("expected write")
    };
    write(
        &writer,
        "primitive ref",
        set(&note, "owner", "EntityRef", Value::EntityRef(a.clone())),
    );
    write(
        &writer,
        "primitive text",
        set(&note, "transcript", "Text", text("primitive zebra")),
    );
    let SlotWriteReceipt::Written { event: merge } = write(
        &writer,
        "merge",
        SlotChange::Merge {
            from: a.clone(),
            into: b.clone(),
        },
    ) else {
        panic!("expected write")
    };
    let reader = store.reader();
    assert!(
        reader
            .slot_links(&note, 10)
            .unwrap()
            .iter()
            .all(|l| l.target == b)
    );
    assert_eq!(reader.slot_backlinks(&b, 10).unwrap().len(), 2);
    assert_eq!(
        reader.slot_entity(&note).unwrap().unwrap().slots["context"]
            .slot
            .value,
        nested(&b)
    );
    assert_eq!(
        reader
            .find_slots(
                &[SlotFilter {
                    selector: selector("Context", None),
                    value: Some(nested(&a))
                }],
                None,
                10
            )
            .unwrap(),
        vec![note.clone()]
    );
    assert_eq!(
        reader.slot_event(note_event).unwrap().unwrap().changes[0]
            .after
            .as_ref()
            .unwrap()
            .slot
            .value,
        nested(&a)
    );
    assert_eq!(reader.search_slots("zebra", 10).unwrap().len(), 2);
    let removal = SlotChange::Remove {
        entity: note.clone(),
        name: "transcript".try_into().unwrap(),
        type_id: "Text".into(),
    };
    let receipt = write(&writer, "remove", removal.clone());
    assert_eq!(write(&writer, "remove", removal), receipt);
    assert_eq!(
        reader.search_slots("zebra", 10).unwrap(),
        vec![SlotSearchHit::Slot {
            entity: note.clone(),
            name: "context".try_into().unwrap(),
            type_id: "Context".into(),
            event: note_event,
            source: "evidence".into()
        }]
    );
    store.undo_merge("evidence", merge).unwrap();
    rebuild(&path).unwrap();
    assert!(
        reader
            .slot_links(&note, 10)
            .unwrap()
            .iter()
            .all(|l| l.target == a)
    );
    assert_eq!(
        reader.slot_entity(&note).unwrap().unwrap().slots["context"]
            .slot
            .value,
        nested(&a)
    );
    assert!(
        reader
            .slot_history(&note, note_event, 20)
            .unwrap()
            .iter()
            .any(|e| matches!(e.kind, SlotEventKind::Remove { .. })
                && e.changes[0].before.is_some()
                && e.changes[0].after.is_none())
    );
}

#[test]
fn named_writes_cannot_shadow_structure_or_override_protected_identities() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir.path().join("slots.db"), true);
    store.put_source("evidence", "proposal evidence").unwrap();
    store.put_source("decision", "confirmed by a user").unwrap();
    let writer = store.slot_writer().unwrap();
    let a = create(&writer, "a");
    let b = create(&writer, "b");
    for (name, ty, value) in [
        ("memory.TagMarks", "Text", text("shadow")),
        (
            "marks",
            "memory.TagMarks",
            Value::Record([("tags".into(), Value::List(vec![]))].into()),
        ),
    ] {
        assert!(
            store
                .apply_trusted_slot("evidence", set(&a, name, ty, value.clone()))
                .is_err()
        );
        assert!(
            block_on(writer.write(
                invocation("shadow"),
                SlotWrite {
                    source: "evidence".into(),
                    change: set(&a, name, ty, value)
                }
            ))
            .is_err()
        );
    }
    let p = store.proposal_writer().unwrap();
    let reader = store.reader();
    let t1 = store.reserve_entity("tag", "first").unwrap();
    let t2 = store.reserve_entity("tag", "second").unwrap();
    p.propose_tag("evidence", &t1, "First").unwrap();
    p.propose_tag("evidence", &t2, "Second").unwrap();
    assert_eq!(reader.phantom_tags(None, 10).unwrap().len(), 2);
    let q = reader
        .open_questions(0, 10)
        .unwrap()
        .into_iter()
        .find(|q| q.id == t1)
        .unwrap();
    store
        .curator()
        .unwrap()
        .decide("decision", &q.choices[0])
        .unwrap();
    assert_eq!(
        reader.approved_tags(None, 10).unwrap(),
        vec![(t1.clone(), "First".into())]
    );
    assert_eq!(
        reader.phantom_tags(None, 10).unwrap(),
        vec![(t2.clone(), "Second".into())]
    );
    p.associate("evidence", &a, &t1).unwrap();
    p.associate("evidence", &b, &t2).unwrap();
    let SlotWriteReceipt::Written { event } = write(
        &writer,
        "union",
        SlotChange::Merge {
            from: a.clone(),
            into: b.clone(),
        },
    ) else {
        panic!("expected write")
    };
    assert_eq!(
        reader.find_tagged(&t1, true, None, 10).unwrap(),
        vec![b.clone()]
    );
    assert_eq!(
        reader.find_tagged(&t2, false, None, 10).unwrap(),
        vec![b.clone()]
    );
    store.undo_merge("evidence", event).unwrap();
    assert_eq!(
        reader.find_tagged(&t1, true, None, 10).unwrap(),
        vec![a.clone()]
    );
    let qid = store.reserve_entity("match", "a-b").unwrap();
    p.propose_match("evidence", &qid, &a, &b).unwrap();
    assert!(
        block_on(writer.write(
            invocation("blocked"),
            SlotWrite {
                source: "evidence".into(),
                change: SlotChange::Merge {
                    from: a.clone(),
                    into: b.clone()
                }
            }
        ))
        .is_err()
    );
    let protected = create(&writer, "protected");
    store
        .apply_trusted_slot(
            "evidence",
            set(
                &protected,
                "protected",
                "HostOnly",
                contact("test@example.invalid"),
            ),
        )
        .unwrap();
    store
        .apply_trusted_slot(
            "evidence",
            SlotChange::Remove {
                entity: protected.clone(),
                name: SlotName::try_from("protected").unwrap(),
                type_id: "HostOnly".into(),
            },
        )
        .unwrap();
    assert!(
        block_on(writer.write(
            invocation("protected merge"),
            SlotWrite {
                source: "evidence".into(),
                change: SlotChange::Merge {
                    from: protected,
                    into: a
                }
            }
        ))
        .is_err()
    );
}

#[test]
fn failed_projection_does_not_consume_named_write_invocation_or_change_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("slots.db");
    let store = open(&path, false);
    store.put_source("evidence", "evidence").unwrap();
    let writer = store.slot_writer().unwrap();
    let entity = create(&writer, "a");
    write(
        &writer,
        "initial",
        set(&entity, "summary", "Text", text("before")),
    );
    let reader = store.reader();
    let before = reader.slot_entity(&entity).unwrap().unwrap();
    let history = reader.slot_history(&entity, 0, 10).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER fail_projection BEFORE INSERT ON memory_slot BEGIN SELECT RAISE(ABORT, 'projection failed'); END;").unwrap();
    let change = set(&entity, "summary", "Text", text("after"));
    assert!(
        block_on(writer.write(
            invocation("update"),
            SlotWrite {
                source: "evidence".into(),
                change: change.clone()
            }
        ))
        .is_err()
    );
    assert_eq!(reader.slot_entity(&entity).unwrap().unwrap(), before);
    assert_eq!(reader.slot_history(&entity, 0, 10).unwrap(), history);
    db.execute_batch("DROP TRIGGER fail_projection;").unwrap();
    let SlotWriteReceipt::Written { event } = write(&writer, "update", change) else {
        panic!("expected write")
    };
    let delta = &reader.slot_event(event).unwrap().unwrap().changes[0];
    assert_eq!(delta.before.as_ref().unwrap().slot.value, text("before"));
    assert_eq!(delta.after.as_ref().unwrap().slot.value, text("after"));
}
