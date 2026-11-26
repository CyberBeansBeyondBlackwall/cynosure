mod support;

use std::process::Command;

use cynosure_base_types::ComponentCatalog;
use cynosure_contract::{
    channel::{InvocationId, InvocationRef, RunId},
    slot::{SlotChange, SlotWrite, SlotWriter},
    types::{EntityId, Value},
};
use cynosure_memory_store::{
    MemoryStore, SlotEventKind, SlotFieldFilter, SlotFilter, SlotSearchHit,
};
use futures_executor::block_on;
use support::{contact, create, fixture, remove_slot, reserve, selector, set, set_slot, written};

#[test]
fn deadline_history_preserves_field_changes_with_sources() {
    let (_tmp, _, store) = fixture();
    store.put_source("mail-2", "Synthetic reschedule").unwrap();
    let task = reserve(&store, "task");
    let owner = reserve(&store, "owner");
    let deadlines = ["2026-06-01T09:00:00Z", "2026-06-11T09:00:00Z"];
    for (i, due) in deadlines.iter().enumerate() {
        set(
            &store,
            ["mail-1", "mail-2"][i],
            &task,
            "task",
            "Assignment",
            Value::Record(
                [
                    ("owner".into(), Value::EntityRef(owner.clone())),
                    ("due".into(), Value::Time((*due).into())),
                ]
                .into(),
            ),
        );
    }
    let reader = store.reader();
    let events = reader.slot_history(&task, 0, 10).unwrap();
    let history: Vec<_> = events
        .iter()
        .map(|event| {
            let SlotEventKind::Set { slot, .. } = &event.kind else {
                panic!("expected set")
            };
            assert!(cynosure_base_types::timestamp_is_valid(&event.at));
            let Value::Record(data) = &slot.value else {
                panic!("expected assignment record")
            };
            (event.source.as_str(), data["due"].clone())
        })
        .collect();
    assert_eq!(
        history,
        [
            ("mail-1", Value::Time(deadlines[0].into())),
            ("mail-2", Value::Time(deadlines[1].into()))
        ]
    );
    let current = reader.slot_entity(&task).unwrap().unwrap();
    assert_eq!(current.slots["task"].event, events[1].id);
    assert_eq!(current.slots["task"].source, "mail-2");
    assert_eq!(
        reader.slot_history(&task, events[0].id, 1).unwrap(),
        events[1..]
    );
}

#[test]
fn chained_undo_updates_canonical_links_without_replaying_unrelated_history() {
    let (_tmp, path, store) = fixture();
    let [a, b, c, d, outside] = ["a", "b", "c", "d", "outside"].map(|key| reserve(&store, key));
    for (entity, email) in [
        (&a, "alpha-token"),
        (&b, "bravo-token"),
        (&c, "charlie-token"),
        (&d, "delta-token"),
    ] {
        set(
            &store,
            "mail-1",
            entity,
            "primary",
            "Contact",
            contact(email),
        );
    }
    set(
        &store,
        "mail-1",
        &outside,
        "task",
        "Assignment",
        Value::Record(
            [
                ("owner".into(), Value::EntityRef(a.clone())),
                ("due".into(), Value::Time("2026-06-01T00:00:00Z".into())),
            ]
            .into(),
        ),
    );
    let merge = |from: &EntityId, into: &EntityId| {
        written(
            store
                .apply_trusted_slot(
                    "mail-1",
                    SlotChange::Merge {
                        from: from.clone(),
                        into: into.clone(),
                    },
                )
                .unwrap(),
        )
    };
    let undo = |merge| store.undo_merge("mail-1", merge);
    let ad = merge(&a, &d);
    undo(ad).unwrap();
    let ab = merge(&a, &b);
    let ac = merge(&a, &c);
    let reader = store.reader();
    assert_eq!(
        reader.slot_entity(&b).unwrap().unwrap().slots["primary"]
            .slot
            .value,
        contact("charlie-token")
    );
    set(
        &store,
        "mail-1",
        &a,
        "primary",
        "Contact",
        contact("update-token"),
    );
    let at = |entity: &EntityId| SlotFieldFilter {
        selector: selector("task", "Assignment"),
        fields: [("owner".into(), Value::EntityRef(entity.clone()))].into(),
    };
    assert_eq!(
        reader
            .find_slots_with_fields(&[], &[at(&c)], None, 10)
            .unwrap(),
        std::slice::from_ref(&outside)
    );
    assert_eq!(reader.slot_links(&outside, 10).unwrap()[0].target, c);
    assert_eq!(reader.slot_backlinks(&a, 10).unwrap()[0].from, outside);
    assert_eq!(reader.slot_backlinks(&c, 10).unwrap()[0].target, c);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(&format!("CREATE TRIGGER no_unrelated_delete BEFORE DELETE ON memory_slot WHEN old.entity IN ('{}', '{}') BEGIN SELECT RAISE(ABORT, 'unrelated replay'); END;", outside.0, d.0)).unwrap();
    undo(ab).unwrap();
    assert_eq!(
        reader.slot_entity(&b).unwrap().unwrap().slots["primary"]
            .slot
            .value,
        contact("bravo-token")
    );
    assert_eq!(reader.slot_entity(&a).unwrap().unwrap().id, c);
    assert!(
        reader
            .slot_history(&b, ab, 10)
            .unwrap()
            .iter()
            .any(|e| e.kind == SlotEventKind::UndoMerge { merge: ab })
    );
    undo(ac).unwrap();
    assert!(undo(ac).is_err());
    assert_eq!(
        reader.slot_entity(&a).unwrap().unwrap().slots["primary"]
            .slot
            .value,
        contact("update-token")
    );
    assert_eq!(reader.slot_links(&outside, 10).unwrap()[0].target, a);
    assert!(reader.slot_backlinks(&c, 10).unwrap().is_empty());
    assert_eq!(
        reader
            .find_slots_with_fields(&[], &[at(&a)], None, 10)
            .unwrap(),
        [outside]
    );
    assert!(
        reader
            .find_slots_with_fields(&[], &[at(&c)], None, 10)
            .unwrap()
            .is_empty()
    );
    db.execute_batch("DROP TRIGGER no_unrelated_delete")
        .unwrap();

    merge(&d, &b);
    let snapshot = || {
        let entities = reader.find_slots(&[], None, 20).unwrap();
        let views: Vec<_> = entities
            .iter()
            .map(|id| {
                (
                    reader.slot_entity(id).unwrap(),
                    reader.slot_links(id, 20).unwrap(),
                    reader.slot_backlinks(id, 20).unwrap(),
                    reader.slot_history(id, 0, 20).unwrap(),
                )
            })
            .collect();
        (
            views,
            reader.search_slots("bravo", 20).unwrap(),
            reader.search_slots("compass", 20).unwrap(),
        )
    };
    let before = snapshot();
    // Force the CLI to restore missing projection and search data, not merely
    // acknowledge a request. The source and event tables remain intact.
    db.execute_batch("DELETE FROM memory_slot_fts; DELETE FROM memory_source_fts;")
        .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_cynosure-memory-store"))
        .arg("rebuild")
        .arg(path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(snapshot(), before);
}

#[test]
fn full_text_indexes_current_slots_and_immutable_source_bodies() {
    let (_tmp, _, store) = fixture();
    let person = reserve(&store, "p");
    let reader = store.reader();
    let body = "Synthetic mailbox: the compass arrived.\nBody continues.";
    assert_eq!(reader.source("mail-1").unwrap().as_deref(), Some(body));
    store.put_source("mail-1", body).unwrap();
    assert!(store.put_source("mail-1", "rewritten").is_err());
    assert_eq!(
        reader.search_slots("COMPASS", 10).unwrap(),
        [SlotSearchHit::Source {
            id: "mail-1".into()
        }]
    );
    let first = set(
        &store,
        "mail-1",
        &person,
        "primary",
        "Contact",
        contact("lantern@example.invalid"),
    );
    assert_eq!(
        reader.search_slots("lantern", 10).unwrap(),
        [SlotSearchHit::Slot {
            entity: person.clone(),
            name: "primary".try_into().unwrap(),
            type_id: "Contact".into(),
            event: first,
            source: "mail-1".into()
        }]
    );
    set(
        &store,
        "mail-1",
        &person,
        "primary",
        "Contact",
        contact("beacon@example.invalid"),
    );
    assert!(reader.search_slots("lantern", 10).unwrap().is_empty());
    let filter = SlotFieldFilter {
        selector: selector("primary", "Contact"),
        fields: [("email".into(), Value::Text("beacon@example.invalid".into()))].into(),
    };
    assert_eq!(
        reader
            .find_slots_with_fields(
                &[SlotFilter {
                    selector: selector("primary", "Contact"),
                    value: None
                }],
                &[filter],
                None,
                10,
            )
            .unwrap(),
        std::slice::from_ref(&person)
    );
    store
        .apply_trusted_slot("mail-1", remove_slot(&person, "primary", "Contact"))
        .unwrap();
    assert!(reader.search_slots("beacon", 10).unwrap().is_empty());
    assert!(
        reader
            .slot_entity(&person)
            .unwrap()
            .unwrap()
            .slots
            .is_empty()
    );
}

#[test]
fn failed_projection_rolls_back_event_and_invocation_receipt() {
    let (_tmp, path, store) = fixture();
    let (person, creation) = create(&store, "mail-1");
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch("CREATE TRIGGER fail_projection BEFORE INSERT ON memory_slot BEGIN SELECT RAISE(ABORT, 'projection failed'); END;").unwrap();
    let writer = store.slot_writer().unwrap();
    let invocation = InvocationRef {
        run: RunId("test".into()),
        invocation: InvocationId("1".into()),
    };
    let request = SlotWrite {
        source: "mail-1".into(),
        change: set_slot(
            &person,
            "primary",
            "Contact",
            contact("first@example.invalid"),
        ),
    };
    assert!(block_on(writer.write(invocation.clone(), request.clone())).is_err());
    let reader = store.reader();
    assert!(
        reader
            .slot_entity(&person)
            .unwrap()
            .unwrap()
            .slots
            .is_empty()
    );
    assert!(
        reader
            .slot_history(&person, creation, 10)
            .unwrap()
            .is_empty()
    );
    db.execute_batch("DROP TRIGGER fail_projection").unwrap();
    let receipt = block_on(writer.write(invocation.clone(), request.clone())).unwrap();
    assert_eq!(
        block_on(writer.write(invocation.clone(), request.clone())).unwrap(),
        receipt
    );
    store.put_source("other", "different evidence").unwrap();
    assert!(
        block_on(writer.write(
            invocation,
            SlotWrite {
                source: "other".into(),
                ..request
            }
        ))
        .is_err()
    );
    assert_eq!(reader.slot_history(&person, creation, 10).unwrap().len(), 1);
}

#[test]
fn generic_writer_cannot_mutate_protected_state_or_merge_around_it() {
    let (_tmp, path, store) = fixture();
    assert!(
        MemoryStore::open(
            path,
            ComponentCatalog::starter(),
            ["Telegram".into()].into()
        )
        .is_err()
    );
    let writer = store.slot_writer().unwrap();
    let apply = |n: &str, source: &str, change| {
        block_on(writer.write(
            InvocationRef {
                run: RunId("test".into()),
                invocation: InvocationId(n.into()),
            },
            SlotWrite {
                source: source.into(),
                change,
            },
        ))
    };
    let [protected, alias, ordinary] =
        ["protected", "alias", "ordinary"].map(|key| reserve(&store, key));
    for (entity, label) in [
        (&protected, "protected"),
        (&alias, "alias"),
        (&ordinary, "ordinary"),
    ] {
        set(
            &store,
            "mail-1",
            entity,
            "primary",
            "Contact",
            contact(label),
        );
    }
    let telegram = || Value::Record([("id".into(), Value::Text("synthetic".into()))].into());
    set(
        &store,
        "mail-1",
        &protected,
        "destination",
        "Telegram",
        telegram(),
    );
    assert!(
        apply(
            "1",
            "mail-1",
            set_slot(&protected, "destination", "Telegram", telegram())
        )
        .is_err()
    );
    assert!(
        apply(
            "2",
            "mail-1",
            remove_slot(&protected, "destination", "Telegram")
        )
        .is_err()
    );
    store
        .apply_trusted_slot(
            "mail-1",
            SlotChange::Merge {
                from: protected.clone(),
                into: alias.clone(),
            },
        )
        .unwrap();
    store
        .apply_trusted_slot("mail-1", remove_slot(&alias, "destination", "Telegram"))
        .unwrap();
    for (seq, from, into) in [
        ("3", &alias, &ordinary),
        ("4", &ordinary, &alias),
        ("5", &ordinary, &protected),
    ] {
        assert!(
            apply(
                seq,
                "mail-1",
                SlotChange::Merge {
                    from: from.clone(),
                    into: into.clone()
                }
            )
            .is_err()
        );
    }
    assert!(
        apply(
            "6",
            "missing-source",
            remove_slot(&ordinary, "primary", "Contact")
        )
        .is_err()
    );
    assert!(
        apply(
            "7",
            "mail-1",
            set_slot(
                &ordinary,
                "primary",
                "Contact",
                Value::Record([("email".into(), Value::Bool(true))].into())
            )
        )
        .is_err()
    );
    assert!(
        apply(
            "8",
            "mail-1",
            set_slot(&ordinary, "primary", "Contact", telegram())
        )
        .is_err()
    );
    assert_eq!(
        store.reader().slot_history(&ordinary, 0, 10).unwrap().len(),
        1
    );
    assert!(apply("9", "mail-1", remove_slot(&ordinary, "primary", "Contact")).is_ok());
    assert!(
        store
            .reader()
            .slot_entity(&ordinary)
            .unwrap()
            .unwrap()
            .slots
            .is_empty()
    );
}

#[test]
fn channel_and_memory_tables_share_one_file_per_user() {
    use cynosure_contract::{
        channel::{Direction, Payload, StreamKey},
        journal::Journal,
    };
    use cynosure_plugin_channels::SqliteJournal;

    let (tmp, path_a, a) = fixture();
    let path_b = tmp.path().join("user-b.sqlite");
    let a_channels = SqliteJournal::open(&path_a).unwrap();
    let b_channels = SqliteJournal::open(&path_b).unwrap();
    let b = support::open(&path_b);
    let contact_a = reserve(&a, "contact");
    let stream = StreamKey {
        plugin: "synthetic-mail".into(),
        direction: Direction::Inbound,
    };
    let event = block_on(a_channels.append(
        stream.clone(),
        Payload::Event {
            event: "arrived".into(),
            run: None,
            value: Value::Text("mail-1".into()),
        },
    ))
    .unwrap();
    set(
        &a,
        "mail-1",
        &contact_a,
        "primary",
        "Contact",
        contact("user-a@example.invalid"),
    );
    let db_a = rusqlite::Connection::open(&path_a).unwrap();
    assert_eq!(
        db_a.query_row(
            "SELECT (SELECT count(*) FROM messages), (SELECT count(*) FROM memory_event)",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        )
        .unwrap(),
        (1, 1)
    );
    assert!(b.reader().slot_entity(&contact_a).unwrap().is_none());
    assert!(b.reader().source("mail-1").unwrap().is_none());
    assert!(b.reader().search_slots("compass", 10).unwrap().is_empty());
    assert!(
        block_on(b_channels.read_after(stream.clone(), 0, 10))
            .unwrap()
            .is_empty()
    );
    b.put_source("mail-1", "Different user's synthetic letter")
        .unwrap();
    let contact_b = reserve(&b, "contact");
    set(
        &b,
        "mail-1",
        &contact_b,
        "primary",
        "Contact",
        contact("user-b@example.invalid"),
    );
    cynosure_memory_store::rebuild(path_a).unwrap();
    assert_eq!(
        block_on(a_channels.read_after(stream, 0, 10)).unwrap(),
        [event]
    );
    assert_eq!(
        a.reader().slot_entity(&contact_a).unwrap().unwrap().slots["primary"]
            .slot
            .value,
        contact("user-a@example.invalid")
    );
    assert_eq!(
        b.reader().slot_entity(&contact_b).unwrap().unwrap().slots["primary"]
            .slot
            .value,
        contact("user-b@example.invalid")
    );
}
