mod support;

use std::{path::Path, sync::Arc};

use cynosure_base_types::ComponentCatalog;
use cynosure_contract::{
    channel::{InvocationId, InvocationRef, RunId},
    memory::{MemoryChange, MemoryWrite, MemoryWriter},
    types::{EntityId, Value},
};
use cynosure_memory_store::{
    ChoiceKind, CurationChoice, EventKind, MemoryReader, MemoryStore, QuestionKind, rebuild,
    register_structure_components,
};
use support::{contact, contact_schema, id, scratch, set};

const EVIDENCE: &str = "mail-1";
const USER: &str = "user-action";
const TAG: &str = "memory.Tag";
const MARKS: &str = "memory.TagMarks";
const MATCH: &str = "memory.UncertainMatch";

fn catalog() -> ComponentCatalog {
    let mut catalog = ComponentCatalog::starter();
    register_structure_components(&mut catalog).unwrap();
    catalog
}

fn open(path: &Path) -> Arc<MemoryStore> {
    Arc::new(MemoryStore::open(path, catalog(), ["Contact".into()].into()).unwrap())
}

fn fixture(path: &Path) -> Arc<MemoryStore> {
    let db = open(path);
    db.put_source(
        EVIDENCE,
        "The synthetic directory repeats the same mailbox.",
    )
    .unwrap();
    db.put_source(USER, "Authenticated user answered the structure question.")
        .unwrap();
    for entity in ["a", "b", "c", "d"] {
        set(
            &db,
            EVIDENCE,
            entity,
            "Contact",
            contact("synthetic@example.test"),
        );
    }
    db
}

fn choice(read: &MemoryReader, question: &EntityId, kind: ChoiceKind) -> CurationChoice {
    read.open_questions(0, 99)
        .unwrap()
        .into_iter()
        .find(|q| &q.id == question)
        .unwrap()
        .choices
        .into_iter()
        .find(|c| c.kind() == kind)
        .unwrap()
}

fn merge(from: &str, into: &str) -> EventKind {
    EventKind::Merge {
        from: id(from),
        into: id(into),
    }
}

#[test]
fn phantom_approval_rejection_and_typed_evidence_questions() {
    let temp = scratch();
    let path = temp.path().join("memory.sqlite");
    let db = fixture(&path);
    let agent = db.proposal_writer().unwrap();
    let curator = db.curator().unwrap();
    let read = db.reader();
    let tag = id("tag");
    let spare = id("spare");
    let possible = id("possible-match");

    let tag_event = agent.propose_tag(EVIDENCE, &tag, "Field team").unwrap();
    agent.associate(EVIDENCE, &id("b"), &tag).unwrap();
    agent.associate(EVIDENCE, &id("a"), &tag).unwrap();
    let match_event = agent
        .propose_match(EVIDENCE, &possible, &id("a"), &id("b"))
        .unwrap();
    agent
        .propose_tag(EVIDENCE, &spare, "Other field team")
        .unwrap();
    agent.associate(EVIDENCE, &id("c"), &spare).unwrap();
    assert!(agent.propose_tag(EVIDENCE, &tag, "Overwritten").is_err());
    assert!(agent.associate(EVIDENCE, &id("a"), &id("missing")).is_err());
    assert!(agent.associate(EVIDENCE, &id("a"), &id("b")).is_err());
    assert!(
        agent
            .propose_match(EVIDENCE, &id("invalid"), &tag, &id("b"))
            .is_err()
    );

    let questions = read.open_questions(0, 2).unwrap();
    assert_eq!(questions[0].event, tag_event);
    assert_eq!(
        questions[0].kind,
        QuestionKind::PhantomTag {
            label: "Field team".into()
        }
    );
    assert_eq!(
        questions[0].choices.each_ref().map(CurationChoice::kind),
        [ChoiceKind::ApproveTag, ChoiceKind::RejectTag]
    );
    assert_eq!(questions[1].event, match_event);
    assert_eq!(
        questions[1].kind,
        QuestionKind::UncertainMatch {
            from: id("a"),
            into: id("b")
        }
    );
    assert_eq!(
        questions[1].choices.each_ref().map(CurationChoice::kind),
        [ChoiceKind::ConfirmMatch, ChoiceKind::KeepSeparate]
    );
    assert_eq!(
        questions[1].choices[0].endpoints(),
        Some((&id("a"), &id("b")))
    );
    assert_eq!(questions[1].evidence, EVIDENCE);
    assert!(
        read.source(&questions[1].evidence)
            .unwrap()
            .unwrap()
            .contains("repeats")
    );
    assert_eq!(read.open_questions(match_event, 1).unwrap()[0].id, spare);

    assert_eq!(
        read.find_tagged(&tag, false, None, 10).unwrap(),
        [id("a"), id("b")]
    );
    assert!(read.find_tagged(&tag, true, None, 10).unwrap().is_empty());
    let approve = &questions[0].choices[0];
    let reject = &questions[0].choices[1];
    assert!(
        open(&path)
            .curator()
            .unwrap()
            .decide(USER, approve)
            .is_err()
    );
    let approval = curator.decide(USER, approve).unwrap();
    assert!(curator.decide(USER, reject).is_err());
    assert_eq!(read.find_tagged(&tag, true, None, 1).unwrap(), [id("a")]);
    assert_eq!(
        read.find_tagged(&tag, true, Some(&id("a")), 1).unwrap(),
        [id("b")]
    );
    let history = read.history(&tag, 0, 99).unwrap();
    assert_eq!(
        history.iter().map(|event| event.id).collect::<Vec<_>>(),
        [tag_event, approval]
    );
    assert_eq!(history[1].source, USER);

    curator
        .decide(USER, &choice(&read, &spare, ChoiceKind::RejectTag))
        .unwrap();
    assert!(agent.associate(EVIDENCE, &id("d"), &spare).is_err());
    assert!(
        read.find_tagged(&spare, false, None, 99)
            .unwrap()
            .is_empty()
    );
    assert_eq!(read.open_questions(0, 99).unwrap().len(), 1);
    assert_eq!(read.links(&id("c"), 10).unwrap()[0].target, spare); // retained evidence
    rebuild(&path).unwrap();
    assert_eq!(
        read.find_tagged(&tag, true, None, 99).unwrap(),
        [id("a"), id("b")]
    );
    assert!(
        read.find_tagged(&spare, false, None, 99)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn synonyms_retarget_marks_and_undo_restores_raw_refs_after_rebuild() {
    let temp = scratch();
    let path = temp.path().join("memory.sqlite");
    let db = fixture(&path);
    let read = db.reader();
    let agent = db.proposal_writer().unwrap();
    let curator = db.curator().unwrap();
    let tag = id("tag");
    let alias = id("alias");
    let other = id("other");
    for (id, label) in [(&tag, "Atlas"), (&alias, "Map book"), (&other, "Gazetteer")] {
        agent.propose_tag(EVIDENCE, id, label).unwrap();
    }
    curator
        .decide(USER, &choice(&read, &tag, ChoiceKind::ApproveTag))
        .unwrap();
    for (entity, target) in [("a", &tag), ("b", &alias), ("c", &alias), ("c", &tag)] {
        agent.associate(EVIDENCE, &id(entity), target).unwrap();
    }
    let approve_alias = choice(&read, &alias, ChoiceKind::ApproveTag);
    let merge_alias = read.synonym_choice(&approve_alias, &tag).unwrap();
    let merge_other = read
        .synonym_choice(&choice(&read, &other, ChoiceKind::ApproveTag), &tag)
        .unwrap();
    let merged = curator.decide(USER, &merge_alias).unwrap();
    assert!(curator.decide(USER, &approve_alias).is_err());
    assert!(curator.decide(USER, &merge_other).is_err()); // target changed
    assert!(
        db.apply_trusted(USER, EventKind::UndoMerge { merge: merged })
            .is_err()
    );
    assert_eq!(read.entity(&alias).unwrap().unwrap().id, tag);
    assert_eq!(read.links(&id("b"), 10).unwrap()[0].target, tag);
    assert_eq!(
        read.find_tagged(&alias, true, None, 99).unwrap(),
        [id("a"), id("b"), id("c")]
    );

    agent.associate(EVIDENCE, &id("d"), &alias).unwrap();
    let related = db.apply_trusted(USER, merge("a", "b")).unwrap();
    let snapshot = read.entity(&id("a")).unwrap().unwrap();
    rebuild(&path).unwrap();
    assert_eq!(read.entity(&id("a")).unwrap().unwrap(), snapshot);
    assert_eq!(
        read.find_tagged(&tag, true, None, 99).unwrap(),
        [id("b"), id("c"), id("d")]
    );
    assert!(curator.undo_tag_merge(USER, related).is_err());

    curator.undo_tag_merge(USER, merged).unwrap();
    assert!(curator.undo_tag_merge(USER, merged).is_err());
    assert!(curator.decide(USER, &approve_alias).is_err()); // merge/undo must not revive an old choice
    assert_eq!(read.entity(&alias).unwrap().unwrap().id, alias);
    assert_eq!(
        read.find_tagged(&tag, true, None, 99).unwrap(),
        [id("b"), id("c")]
    );
    assert_eq!(
        read.find_tagged(&alias, false, None, 99).unwrap(),
        [id("b"), id("c"), id("d")]
    );
    assert!(read.find_tagged(&alias, true, None, 99).unwrap().is_empty());
    db.apply_trusted(USER, EventKind::UndoMerge { merge: related })
        .unwrap();
    for rebuild_now in [false, true] {
        if rebuild_now {
            rebuild(&path).unwrap();
        }
        assert_eq!(
            read.find_tagged(&tag, true, None, 99).unwrap(),
            [id("a"), id("c")]
        );
        assert_eq!(
            read.find_tagged(&alias, false, None, 99).unwrap(),
            [id("b"), id("c"), id("d")]
        );
        assert_eq!(read.links(&id("d"), 10).unwrap()[0].target, alias);
        assert!(
            read.history(&alias, 0, 99)
                .unwrap()
                .iter()
                .any(|e| matches!(e.kind, EventKind::UndoMerge { merge } if merge == merged))
        );
    }
}

#[test]
fn match_choices_check_both_current_endpoints_under_the_write_transaction() {
    let temp = scratch();
    let path = temp.path().join("memory.sqlite");
    let db = fixture(&path);
    let agent = db.proposal_writer().unwrap();
    let curator = db.curator().unwrap();
    let read = db.reader();
    let question = id("match");
    agent
        .propose_match(EVIDENCE, &question, &id("a"), &id("b"))
        .unwrap();
    let confirm = choice(&read, &question, ChoiceKind::ConfirmMatch);
    let keep = choice(&read, &question, ChoiceKind::KeepSeparate);

    // Write with a separately opened store while the displayed choice exists.
    let other = open(&path);
    let m = other.apply_trusted(USER, merge("b", "c")).unwrap();
    assert!(curator.decide(USER, &confirm).is_err());
    assert!(curator.decide(USER, &keep).is_err());
    assert_eq!(
        choice(&read, &question, ChoiceKind::ConfirmMatch).endpoints(),
        Some((&id("a"), &id("c")))
    );
    other
        .apply_trusted(USER, EventKind::UndoMerge { merge: m })
        .unwrap();
    rebuild(&path).unwrap();
    assert!(curator.decide(USER, &confirm).is_err()); // same IDs, different revisions
    assert_eq!(read.history(&question, 0, 99).unwrap().len(), 1);
    let confirm = choice(&read, &question, ChoiceKind::ConfirmMatch);
    assert!(curator.decide("unknown-decision-source", &confirm).is_err());
    assert_eq!(read.entity(&id("a")).unwrap().unwrap().id, id("a"));
    curator.decide(USER, &confirm).unwrap();
    assert!(curator.decide(USER, &confirm).is_err());
    assert_eq!(read.entity(&id("a")).unwrap().unwrap().id, id("b"));
    assert!(read.open_questions(0, 99).unwrap().is_empty());
    rebuild(&path).unwrap();
    assert_eq!(read.entity(&id("a")).unwrap().unwrap().id, id("b"));
    assert!(read.open_questions(0, 99).unwrap().is_empty());
}

#[test]
fn generic_flow_cannot_edit_curated_components_or_merge_protected_aliases() {
    let temp = scratch();
    let db = fixture(&temp.path().join("memory.sqlite"));
    let agent = db.proposal_writer().unwrap();
    let curator = db.curator().unwrap();
    let read = db.reader();
    let flow = db.flow_writer().unwrap();
    let tag = id("tag");
    let alias = id("alias");
    let question = id("match");
    agent.propose_tag(EVIDENCE, &tag, "Atlas").unwrap();
    agent.propose_tag(EVIDENCE, &alias, "Map book").unwrap();
    agent.associate(EVIDENCE, &id("a"), &alias).unwrap();
    agent
        .propose_match(EVIDENCE, &question, &id("a"), &id("b"))
        .unwrap();
    curator
        .decide(USER, &choice(&read, &tag, ChoiceKind::ApproveTag))
        .unwrap();
    let synonym = read
        .synonym_choice(&choice(&read, &alias, ChoiceKind::ApproveTag), &tag)
        .unwrap();
    curator.decide(USER, &synonym).unwrap();

    let mut invocation = 0;
    macro_rules! write {
        ($change:expr) => {{
            invocation += 1;
            futures_executor::block_on(flow.write(
                InvocationRef {
                    run: RunId("flow".into()),
                    invocation: InvocationId(invocation.to_string()),
                },
                MemoryWrite {
                    source: EVIDENCE.into(),
                    change: $change,
                },
            ))
        }};
    }
    let catalog = catalog();
    for (entity, kind) in [(tag, TAG), (question.clone(), MATCH), (id("a"), MARKS)] {
        let component = &read.entity(&entity).unwrap().unwrap().components[kind];
        let mut forged = component.data.clone();
        if kind != MARKS {
            forged.insert(
                "status".into(),
                Value::Sum {
                    variant: if kind == TAG { "rejected" } else { "distinct" }.into(),
                    payload: None,
                },
            );
        }
        assert!(
            write!(MemoryChange::Set {
                entity: entity.clone(),
                component: kind.into(),
                schema: catalog.description(kind).unwrap().fields.clone(),
                data: forged.clone()
            })
            .is_err()
        );
        assert!(
            write!(MemoryChange::Remove {
                entity: entity.clone(),
                component: kind.into()
            })
            .is_err()
        );
        assert!(
            db.apply_trusted(
                USER,
                EventKind::Set {
                    entity,
                    component: kind.into(),
                    data: forged
                }
            )
            .is_err()
        );
    }
    assert!(
        write!(MemoryChange::Set {
            entity: alias.clone(),
            component: "Contact".into(),
            schema: contact_schema(),
            data: contact("new@example.test")
        })
        .is_err()
    );
    for (from, into) in [("a", "alias"), ("alias", "a"), ("a", "match"), ("a", "b")] {
        assert!(
            write!(MemoryChange::Merge {
                from: id(from),
                into: id(into)
            })
            .is_err()
        );
    }
    assert!(
        write!(MemoryChange::Merge {
            from: id("c"),
            into: id("a")
        })
        .is_ok()
    );
    assert!(
        write!(MemoryChange::Merge {
            from: id("b"),
            into: id("c")
        })
        .is_err()
    );
    curator
        .decide(USER, &choice(&read, &question, ChoiceKind::KeepSeparate))
        .unwrap();
    assert!(
        write!(MemoryChange::Merge {
            from: id("c"),
            into: id("b")
        })
        .is_err()
    );
    assert!(read.open_questions(0, 99).unwrap().is_empty());
    assert_eq!(read.find_tagged(&alias, true, None, 99).unwrap(), [id("a")]);
}

#[test]
fn legacy_catalog_reopens_but_opt_in_cannot_rewrite_it_or_allowlist_reserved_kinds() {
    let (_temp, path, db) = support::fixture();
    set(
        &db,
        EVIDENCE,
        "a",
        "Contact",
        contact("legacy@example.test"),
    );
    drop(db);
    let db = support::open(&path);
    assert!(db.proposal_writer().is_err());
    assert!(db.curator().is_err());
    assert!(
        db.reader()
            .find_tagged(&id("tag"), true, None, 10)
            .unwrap()
            .is_empty()
    );
    assert!(db.reader().open_questions(0, 10).unwrap().is_empty());
    assert!(
        MemoryStore::open(
            &path,
            catalog(),
            ["Contact".into(), "Assignment".into()].into()
        )
        .is_err()
    );
    assert!(
        support::open(&path)
            .reader()
            .entity(&id("a"))
            .unwrap()
            .is_some()
    );
    for reserved in [TAG, MARKS, MATCH] {
        assert!(
            MemoryStore::open(
                path.with_file_name("new.sqlite"),
                catalog(),
                [reserved.into()].into()
            )
            .is_err()
        );
    }
}
