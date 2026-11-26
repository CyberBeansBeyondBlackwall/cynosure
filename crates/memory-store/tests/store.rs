mod support;

use std::process::Command;

use cynosure_base_types::ComponentCatalog;
use cynosure_contract::{
    channel::{InvocationId, InvocationRef, RunId},
    memory::{MemoryChange, MemoryWrite, MemoryWriter},
    types::{Bindings, Type, Value},
};
use cynosure_memory_store::{AttributeFilter, EventKind, MemoryStore, SearchHit};
use futures_executor::block_on;
use support::{contact, contact_schema, fixture, id, set};

#[test]
fn deadline_history_preserves_field_changes_with_sources() {
    let (_tmp, _, store) = fixture();
    store.put_source("mail-2", "Synthetic reschedule").unwrap();
    let deadlines = ["2026-06-01T09:00:00Z", "2026-06-11T09:00:00Z"];
    for (i, due) in deadlines.iter().enumerate() {
        set(
            &store,
            ["mail-1", "mail-2"][i],
            "task",
            "Assignment",
            [
                ("owner".into(), Value::EntityRef(id("owner"))),
                ("due".into(), Value::Time((*due).into())),
            ]
            .into(),
        );
    }
    let reader = store.reader();
    let events = reader.history(&id("task"), 0, 10).unwrap();
    let history: Vec<_> = events
        .iter()
        .map(|event| {
            let EventKind::Set { data, .. } = &event.kind else {
                panic!("expected set")
            };
            assert!(cynosure_base_types::timestamp_is_valid(&event.at));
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
    let current = reader.entity(&id("task")).unwrap().unwrap();
    assert_eq!(current.components["Assignment"].event, events[1].id);
    assert_eq!(current.components["Assignment"].source, "mail-2");
    assert_eq!(
        reader.history(&id("task"), events[0].id, 1).unwrap(),
        events[1..]
    );
}

#[test]
fn chained_undo_updates_canonical_links_without_replaying_unrelated_history() {
    let (_tmp, path, store) = fixture();
    for (name, email) in [
        ("a", "alpha-token"),
        ("b", "bravo-token"),
        ("c", "charlie-token"),
        ("d", "delta-token"),
    ] {
        set(&store, "mail-1", name, "Contact", contact(email));
    }
    set(
        &store,
        "mail-1",
        "outside",
        "Assignment",
        [
            ("owner".into(), Value::EntityRef(id("a"))),
            ("due".into(), Value::Time("2026-06-01T00:00:00Z".into())),
        ]
        .into(),
    );
    let merge = |from, into| {
        store
            .apply_trusted(
                "mail-1",
                EventKind::Merge {
                    from: id(from),
                    into: id(into),
                },
            )
            .unwrap()
    };
    let undo = |merge| store.apply_trusted("mail-1", EventKind::UndoMerge { merge });
    let ad = merge("a", "d");
    undo(ad).unwrap();
    let ab = merge("a", "b");
    let ac = merge("a", "c");
    let reader = store.reader();
    assert_eq!(
        reader.entity(&id("b")).unwrap().unwrap().components["Contact"].data,
        contact("charlie-token")
    );
    set(&store, "mail-1", "a", "Contact", contact("update-token"));
    let at = |name: &str| AttributeFilter {
        component: "Assignment".into(),
        field: "owner".into(),
        value: Value::EntityRef(id(name)),
    };
    assert_eq!(
        reader.find(&[], &[at("c")], None, 10).unwrap(),
        [id("outside")]
    );
    assert_eq!(reader.links(&id("outside"), 10).unwrap()[0].target, id("c"));
    assert_eq!(
        reader.backlinks(&id("a"), 10).unwrap()[0].from,
        id("outside")
    );
    assert_eq!(reader.backlinks(&id("c"), 10).unwrap()[0].target, id("c"));
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER no_unrelated_delete BEFORE DELETE ON memory_component WHEN old.entity IN ('outside', 'd') BEGIN SELECT RAISE(ABORT, 'unrelated replay'); END;").unwrap();
    undo(ab).unwrap();
    assert_eq!(
        reader.entity(&id("b")).unwrap().unwrap().components["Contact"].data,
        contact("bravo-token")
    );
    assert_eq!(reader.entity(&id("a")).unwrap().unwrap().id, id("c"));
    assert!(
        reader
            .history(&id("b"), ab, 10)
            .unwrap()
            .iter()
            .any(|e| e.kind == EventKind::UndoMerge { merge: ab })
    );
    undo(ac).unwrap();
    assert!(undo(ac).is_err());
    assert_eq!(
        reader.entity(&id("a")).unwrap().unwrap().components["Contact"].data,
        contact("update-token")
    );
    assert_eq!(reader.links(&id("outside"), 10).unwrap()[0].target, id("a"));
    assert!(reader.backlinks(&id("c"), 10).unwrap().is_empty());
    assert_eq!(
        reader.find(&[], &[at("a")], None, 10).unwrap(),
        [id("outside")]
    );
    assert!(reader.find(&[], &[at("c")], None, 10).unwrap().is_empty());
    db.execute_batch("DROP TRIGGER no_unrelated_delete")
        .unwrap();

    merge("d", "b");
    let snapshot = || {
        let entities = reader.find(&[], &[], None, 20).unwrap();
        let views: Vec<_> = entities
            .iter()
            .map(|id| {
                (
                    reader.entity(id).unwrap(),
                    reader.links(id, 20).unwrap(),
                    reader.backlinks(id, 20).unwrap(),
                    reader.history(id, 0, 20).unwrap(),
                )
            })
            .collect();
        (
            views,
            reader.search("bravo", 20).unwrap(),
            reader.search("compass", 20).unwrap(),
        )
    };
    let before = snapshot();
    // Force the CLI to restore missing projection and search data, not merely
    // acknowledge a request. The source and event tables remain intact.
    db.execute_batch("DELETE FROM memory_component_fts; DELETE FROM memory_source_fts;")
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
fn full_text_indexes_current_components_and_immutable_source_bodies() {
    let (_tmp, _, store) = fixture();
    let reader = store.reader();
    let body = "Synthetic mailbox: the compass arrived.\nBody continues.";
    assert_eq!(reader.source("mail-1").unwrap().as_deref(), Some(body));
    store.put_source("mail-1", body).unwrap();
    assert!(store.put_source("mail-1", "rewritten").is_err());
    assert_eq!(
        reader.search("COMPASS", 10).unwrap(),
        [SearchHit::Source {
            id: "mail-1".into()
        }]
    );
    set(
        &store,
        "mail-1",
        "p",
        "Contact",
        contact("lantern@example.invalid"),
    );
    assert_eq!(
        reader.search("lantern", 10).unwrap(),
        [SearchHit::Component {
            entity: id("p"),
            component: "Contact".into(),
            source: "mail-1".into()
        }]
    );
    set(
        &store,
        "mail-1",
        "p",
        "Contact",
        contact("beacon@example.invalid"),
    );
    assert!(reader.search("lantern", 10).unwrap().is_empty());
    let filter = AttributeFilter {
        component: "Contact".into(),
        field: "email".into(),
        value: Value::Text("beacon@example.invalid".into()),
    };
    assert_eq!(
        reader
            .find(&["Contact".into()], &[filter], None, 10)
            .unwrap(),
        [id("p")]
    );
    store
        .apply_trusted(
            "mail-1",
            EventKind::Remove {
                entity: id("p"),
                component: "Contact".into(),
            },
        )
        .unwrap();
    assert!(reader.search("beacon", 10).unwrap().is_empty());
    assert!(
        reader
            .entity(&id("p"))
            .unwrap()
            .unwrap()
            .components
            .is_empty()
    );
}

#[test]
fn failed_projection_rolls_back_event_and_invocation_receipt() {
    let (_tmp, path, store) = fixture();
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch("CREATE TRIGGER fail_projection BEFORE INSERT ON memory_component BEGIN SELECT RAISE(ABORT, 'projection failed'); END;").unwrap();
    let writer = store.flow_writer().unwrap();
    let invocation = InvocationRef {
        run: RunId("test".into()),
        invocation: InvocationId("1".into()),
    };
    let request = MemoryWrite {
        source: "mail-1".into(),
        change: MemoryChange::Set {
            entity: id("person"),
            component: "Contact".into(),
            schema: contact_schema(),
            data: contact("first@example.invalid"),
        },
    };
    assert!(block_on(writer.write(invocation.clone(), request.clone())).is_err());
    let reader = store.reader();
    assert!(reader.entity(&id("person")).unwrap().is_none());
    assert!(reader.history(&id("person"), 0, 10).unwrap().is_empty());
    db.execute_batch("DROP TRIGGER fail_projection").unwrap();
    let seq = block_on(writer.write(invocation.clone(), request.clone())).unwrap();
    assert_eq!(
        block_on(writer.write(invocation.clone(), request.clone())).unwrap(),
        seq
    );
    store.put_source("other", "different evidence").unwrap();
    assert!(
        block_on(writer.write(
            invocation,
            MemoryWrite {
                source: "other".into(),
                ..request
            }
        ))
        .is_err()
    );
    assert_eq!(reader.history(&id("person"), 0, 10).unwrap().len(), 1);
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
    let writer = store.flow_writer().unwrap();
    let apply = |n: &str, source: &str, change| {
        block_on(writer.write(
            InvocationRef {
                run: RunId("test".into()),
                invocation: InvocationId(n.into()),
            },
            MemoryWrite {
                source: source.into(),
                change,
            },
        ))
    };
    for name in ["protected", "alias", "ordinary"] {
        set(&store, "mail-1", name, "Contact", contact(name));
    }
    let field = || Bindings::from([("id".into(), Value::Text("synthetic".into()))]);
    set(&store, "mail-1", "protected", "Telegram", field());
    assert!(
        apply(
            "1",
            "mail-1",
            MemoryChange::Set {
                entity: id("protected"),
                component: "Telegram".into(),
                schema: [("id".into(), Type::Text)].into(),
                data: field()
            }
        )
        .is_err()
    );
    assert!(
        apply(
            "2",
            "mail-1",
            MemoryChange::Remove {
                entity: id("protected"),
                component: "Telegram".into()
            }
        )
        .is_err()
    );
    store
        .apply_trusted(
            "mail-1",
            EventKind::Merge {
                from: id("protected"),
                into: id("alias"),
            },
        )
        .unwrap();
    store
        .apply_trusted(
            "mail-1",
            EventKind::Remove {
                entity: id("alias"),
                component: "Telegram".into(),
            },
        )
        .unwrap();
    for (seq, from, into) in [
        ("3", "alias", "ordinary"),
        ("4", "ordinary", "alias"),
        ("5", "ordinary", "protected"),
    ] {
        assert!(
            apply(
                seq,
                "mail-1",
                MemoryChange::Merge {
                    from: id(from),
                    into: id(into)
                }
            )
            .is_err()
        );
    }
    assert!(
        apply(
            "6",
            "missing-source",
            MemoryChange::Remove {
                entity: id("ordinary"),
                component: "Contact".into()
            }
        )
        .is_err()
    );
    assert!(
        apply(
            "7",
            "mail-1",
            MemoryChange::Set {
                entity: id("ordinary"),
                component: "Contact".into(),
                schema: [("email".into(), Type::Bool)].into(),
                data: contact("ordinary")
            }
        )
        .is_err()
    );
    assert!(
        apply(
            "8",
            "mail-1",
            MemoryChange::Set {
                entity: id("ordinary"),
                component: "Contact".into(),
                schema: contact_schema(),
                data: field()
            }
        )
        .is_err()
    );
    assert_eq!(
        store
            .reader()
            .history(&id("ordinary"), 0, 10)
            .unwrap()
            .len(),
        1
    );
    assert!(
        apply(
            "9",
            "mail-1",
            MemoryChange::Remove {
                entity: id("ordinary"),
                component: "Contact".into()
            }
        )
        .is_ok()
    );
    assert!(
        store
            .reader()
            .entity(&id("ordinary"))
            .unwrap()
            .unwrap()
            .components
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
        "contact",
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
    assert!(b.reader().entity(&id("contact")).unwrap().is_none());
    assert!(b.reader().source("mail-1").unwrap().is_none());
    assert!(b.reader().search("compass", 10).unwrap().is_empty());
    assert!(
        block_on(b_channels.read_after(stream.clone(), 0, 10))
            .unwrap()
            .is_empty()
    );
    b.put_source("mail-1", "Different user's synthetic letter")
        .unwrap();
    set(
        &b,
        "mail-1",
        "contact",
        "Contact",
        contact("user-b@example.invalid"),
    );
    cynosure_memory_store::rebuild(path_a).unwrap();
    assert_eq!(
        block_on(a_channels.read_after(stream, 0, 10)).unwrap(),
        [event]
    );
    assert_eq!(
        a.reader()
            .entity(&id("contact"))
            .unwrap()
            .unwrap()
            .components["Contact"]
            .data,
        contact("user-a@example.invalid")
    );
    assert_eq!(
        b.reader()
            .entity(&id("contact"))
            .unwrap()
            .unwrap()
            .components["Contact"]
            .data,
        contact("user-b@example.invalid")
    );
}
