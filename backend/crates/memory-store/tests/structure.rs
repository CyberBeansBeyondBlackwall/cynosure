mod support;

use std::{path::Path, sync::Arc};

use cynosure_base_types::ComponentCatalog;
use cynosure_contract::{
    channel::{InvocationId, InvocationRef, RunId},
    slot::{SlotChange, SlotWrite, SlotWriter},
    types::{EntityId, Value},
};
use cynosure_memory_store::{
    ChoiceKind, CurationChoice, MemoryReader, MemoryStore, QuestionKind, SlotEventKind, rebuild,
    register_structure_components,
};
use support::{contact, remove_slot, reserve, scratch, set, set_slot, written};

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

fn fixture(path: &Path) -> (Arc<MemoryStore>, [EntityId; 4]) {
    let db = open(path);
    db.put_source(
        EVIDENCE,
        "The synthetic directory repeats the same mailbox.",
    )
    .unwrap();
    db.put_source(USER, "Authenticated user answered the structure question.")
        .unwrap();
    let mut ids = ["a", "b", "c", "d"].map(|key| reserve(&db, key));
    ids.sort(); // Tests assert ID order, not the order of UUID allocation.
    for entity in &ids {
        set(
            &db,
            EVIDENCE,
            entity,
            "primary",
            "Contact",
            contact("synthetic@example.test"),
        );
    }
    (db, ids)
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

fn merge(db: &MemoryStore, from: &EntityId, into: &EntityId) -> i64 {
    written(
        db.apply_trusted_slot(
            USER,
            SlotChange::Merge {
                from: from.clone(),
                into: into.clone(),
            },
        )
        .unwrap(),
    )
}

#[test]
fn phantom_approval_rejection_and_typed_evidence_questions() {
    let temp = scratch();
    let path = temp.path().join("memory.sqlite");
    let (db, [a, b, c, d]) = fixture(&path);
    let agent = db.proposal_writer().unwrap();
    let curator = db.curator().unwrap();
    let read = db.reader();
    let tag = reserve(&db, "tag");
    let spare = reserve(&db, "spare");
    let possible = reserve(&db, "possible-match");
    let invalid = reserve(&db, "invalid-match");
    let missing = reserve(&db, "missing-tag");

    let tag_event = agent.propose_tag(EVIDENCE, &tag, "Field team").unwrap();
    agent.associate(EVIDENCE, &b, &tag).unwrap();
    agent.associate(EVIDENCE, &a, &tag).unwrap();
    let match_event = agent.propose_match(EVIDENCE, &possible, &a, &b).unwrap();
    agent
        .propose_tag(EVIDENCE, &spare, "Other field team")
        .unwrap();
    agent.associate(EVIDENCE, &c, &spare).unwrap();
    assert!(agent.propose_tag(EVIDENCE, &tag, "Overwritten").is_err());
    assert!(agent.associate(EVIDENCE, &a, &missing).is_err());
    assert!(agent.associate(EVIDENCE, &a, &b).is_err());
    assert!(agent.propose_match(EVIDENCE, &invalid, &tag, &b).is_err());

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
            from: a.clone(),
            into: b.clone()
        }
    );
    assert_eq!(
        questions[1].choices.each_ref().map(CurationChoice::kind),
        [ChoiceKind::ConfirmMatch, ChoiceKind::KeepSeparate]
    );
    assert_eq!(questions[1].choices[0].endpoints(), Some((&a, &b)));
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
        [a.clone(), b.clone()]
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
    assert_eq!(
        read.find_tagged(&tag, true, None, 1).unwrap(),
        std::slice::from_ref(&a)
    );
    assert_eq!(
        read.find_tagged(&tag, true, Some(&a), 1).unwrap(),
        std::slice::from_ref(&b)
    );
    let history = read.slot_history(&tag, 0, 99).unwrap();
    assert_eq!(
        history.iter().map(|event| event.id).collect::<Vec<_>>(),
        [tag_event, approval]
    );
    assert_eq!(history[1].source, USER);

    curator
        .decide(USER, &choice(&read, &spare, ChoiceKind::RejectTag))
        .unwrap();
    assert!(agent.associate(EVIDENCE, &d, &spare).is_err());
    assert!(
        read.find_tagged(&spare, false, None, 99)
            .unwrap()
            .is_empty()
    );
    assert_eq!(read.open_questions(0, 99).unwrap().len(), 1);
    assert_eq!(read.slot_links(&c, 10).unwrap()[0].target, spare); // retained evidence
    rebuild(&path).unwrap();
    assert_eq!(
        read.find_tagged(&tag, true, None, 99).unwrap(),
        [a.clone(), b.clone()]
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
    let (db, [a, b, c, d]) = fixture(&path);
    let read = db.reader();
    let agent = db.proposal_writer().unwrap();
    let curator = db.curator().unwrap();
    let tag = reserve(&db, "tag");
    let alias = reserve(&db, "alias");
    let other = reserve(&db, "other");
    for (id, label) in [(&tag, "Atlas"), (&alias, "Map book"), (&other, "Gazetteer")] {
        agent.propose_tag(EVIDENCE, id, label).unwrap();
    }
    curator
        .decide(USER, &choice(&read, &tag, ChoiceKind::ApproveTag))
        .unwrap();
    for (entity, target) in [(&a, &tag), (&b, &alias), (&c, &alias), (&c, &tag)] {
        agent.associate(EVIDENCE, entity, target).unwrap();
    }
    let approve_alias = choice(&read, &alias, ChoiceKind::ApproveTag);
    let merge_alias = read.synonym_choice(&approve_alias, &tag).unwrap();
    let merge_other = read
        .synonym_choice(&choice(&read, &other, ChoiceKind::ApproveTag), &tag)
        .unwrap();
    let merged = curator.decide(USER, &merge_alias).unwrap();
    assert!(curator.decide(USER, &approve_alias).is_err());
    assert!(curator.decide(USER, &merge_other).is_err()); // target changed
    assert!(db.undo_merge(USER, merged).is_err());
    assert_eq!(read.slot_entity(&alias).unwrap().unwrap().id, tag);
    assert_eq!(read.slot_links(&b, 10).unwrap()[0].target, tag);
    assert_eq!(
        read.find_tagged(&alias, true, None, 99).unwrap(),
        [a.clone(), b.clone(), c.clone()]
    );

    agent.associate(EVIDENCE, &d, &alias).unwrap();
    let related = merge(&db, &a, &b);
    let snapshot = read.slot_entity(&a).unwrap().unwrap();
    rebuild(&path).unwrap();
    assert_eq!(read.slot_entity(&a).unwrap().unwrap(), snapshot);
    assert_eq!(
        read.find_tagged(&tag, true, None, 99).unwrap(),
        [b.clone(), c.clone(), d.clone()]
    );
    assert!(curator.undo_tag_merge(USER, related).is_err());

    curator.undo_tag_merge(USER, merged).unwrap();
    assert!(curator.undo_tag_merge(USER, merged).is_err());
    assert!(curator.decide(USER, &approve_alias).is_err()); // merge/undo must not revive an old choice
    assert_eq!(read.slot_entity(&alias).unwrap().unwrap().id, alias);
    assert_eq!(
        read.find_tagged(&tag, true, None, 99).unwrap(),
        [b.clone(), c.clone()]
    );
    assert_eq!(
        read.find_tagged(&alias, false, None, 99).unwrap(),
        [b.clone(), c.clone(), d.clone()]
    );
    assert!(read.find_tagged(&alias, true, None, 99).unwrap().is_empty());
    db.undo_merge(USER, related).unwrap();
    for rebuild_now in [false, true] {
        if rebuild_now {
            rebuild(&path).unwrap();
        }
        assert_eq!(
            read.find_tagged(&tag, true, None, 99).unwrap(),
            [a.clone(), c.clone()]
        );
        assert_eq!(
            read.find_tagged(&alias, false, None, 99).unwrap(),
            [b.clone(), c.clone(), d.clone()]
        );
        assert_eq!(read.slot_links(&d, 10).unwrap()[0].target, alias);
        assert!(
            read.slot_history(&alias, 0, 99)
                .unwrap()
                .iter()
                .any(|e| matches!(e.kind, SlotEventKind::UndoMerge { merge } if merge == merged))
        );
    }
}

#[test]
fn match_choices_check_both_current_endpoints_under_the_write_transaction() {
    let temp = scratch();
    let path = temp.path().join("memory.sqlite");
    let (db, [a, b, c, _]) = fixture(&path);
    let agent = db.proposal_writer().unwrap();
    let curator = db.curator().unwrap();
    let read = db.reader();
    let question = reserve(&db, "match");
    agent.propose_match(EVIDENCE, &question, &a, &b).unwrap();
    let confirm = choice(&read, &question, ChoiceKind::ConfirmMatch);
    let keep = choice(&read, &question, ChoiceKind::KeepSeparate);

    // Write with a separately opened store while the displayed choice exists.
    let other = open(&path);
    let m = merge(&other, &b, &c);
    assert!(curator.decide(USER, &confirm).is_err());
    assert!(curator.decide(USER, &keep).is_err());
    assert_eq!(
        choice(&read, &question, ChoiceKind::ConfirmMatch).endpoints(),
        Some((&a, &c))
    );
    other.undo_merge(USER, m).unwrap();
    rebuild(&path).unwrap();
    assert!(curator.decide(USER, &confirm).is_err()); // same IDs, different revisions
    assert_eq!(read.slot_history(&question, 0, 99).unwrap().len(), 1);
    let confirm = choice(&read, &question, ChoiceKind::ConfirmMatch);
    assert!(curator.decide("unknown-decision-source", &confirm).is_err());
    assert_eq!(read.slot_entity(&a).unwrap().unwrap().id, a.clone());
    curator.decide(USER, &confirm).unwrap();
    assert!(curator.decide(USER, &confirm).is_err());
    assert_eq!(read.slot_entity(&a).unwrap().unwrap().id, b.clone());
    assert!(read.open_questions(0, 99).unwrap().is_empty());
    rebuild(&path).unwrap();
    assert_eq!(read.slot_entity(&a).unwrap().unwrap().id, b.clone());
    assert!(read.open_questions(0, 99).unwrap().is_empty());
}

#[test]
fn generic_flow_cannot_edit_curated_slots_or_merge_protected_aliases() {
    let temp = scratch();
    let (db, [a, b, c, _]) = fixture(&temp.path().join("memory.sqlite"));
    let agent = db.proposal_writer().unwrap();
    let curator = db.curator().unwrap();
    let read = db.reader();
    let flow = db.slot_writer().unwrap();
    let tag = reserve(&db, "tag");
    let alias = reserve(&db, "alias");
    let question = reserve(&db, "match");
    agent.propose_tag(EVIDENCE, &tag, "Atlas").unwrap();
    agent.propose_tag(EVIDENCE, &alias, "Map book").unwrap();
    agent.associate(EVIDENCE, &a, &alias).unwrap();
    agent.propose_match(EVIDENCE, &question, &a, &b).unwrap();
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
                SlotWrite {
                    source: EVIDENCE.into(),
                    change: $change,
                },
            ))
        }};
    }
    for (entity, kind) in [(&tag, TAG), (&question, MATCH), (&a, MARKS)] {
        let view = read.slot_entity(entity).unwrap().unwrap();
        let Value::Record(mut forged) = view.slots[kind].slot.value.clone() else {
            panic!("expected structure record");
        };
        if kind != MARKS {
            forged.insert(
                "status".into(),
                Value::Sum {
                    variant: if kind == TAG { "rejected" } else { "distinct" }.into(),
                    payload: None,
                },
            );
        }
        let change = set_slot(entity, kind, kind, Value::Record(forged));
        assert!(write!(change.clone()).is_err());
        assert!(write!(remove_slot(entity, kind, kind)).is_err());
        assert!(db.apply_trusted_slot(USER, change).is_err());
    }
    assert!(
        write!(set_slot(
            &alias,
            "primary",
            "Contact",
            contact("new@example.test")
        ))
        .is_err()
    );
    for (from, into) in [(&a, &alias), (&alias, &a), (&a, &question), (&a, &b)] {
        assert!(
            write!(SlotChange::Merge {
                from: from.clone(),
                into: into.clone()
            })
            .is_err()
        );
    }
    assert!(
        write!(SlotChange::Merge {
            from: c.clone(),
            into: a.clone()
        })
        .is_ok()
    );
    assert!(
        write!(SlotChange::Merge {
            from: b.clone(),
            into: c.clone()
        })
        .is_err()
    );
    curator
        .decide(USER, &choice(&read, &question, ChoiceKind::KeepSeparate))
        .unwrap();
    assert!(
        write!(SlotChange::Merge {
            from: c.clone(),
            into: b.clone()
        })
        .is_err()
    );
    assert!(read.open_questions(0, 99).unwrap().is_empty());
    assert_eq!(
        read.find_tagged(&alias, true, None, 99).unwrap(),
        std::slice::from_ref(&a)
    );
}

#[test]
fn catalog_without_structure_reopens_but_cannot_be_rewritten_or_allowlist_reserved_kinds() {
    let (_temp, path, db) = support::fixture();
    let a = reserve(&db, "a");
    let tag = reserve(&db, "tag");
    set(
        &db,
        EVIDENCE,
        &a,
        "primary",
        "Contact",
        contact("synthetic@example.test"),
    );
    drop(db);
    let db = support::open(&path);
    assert!(db.proposal_writer().is_err());
    assert!(db.curator().is_err());
    assert!(
        db.reader()
            .find_tagged(&tag, true, None, 10)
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
            .slot_entity(&a)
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

#[test]
fn proposals_reject_caller_chosen_uuids_without_a_reservation() {
    let temp = scratch();
    let (db, [a, b, ..]) = fixture(&temp.path().join("memory.sqlite"));
    let writer = db.proposal_writer().unwrap();
    let tag = EntityId("f7c7882b-f5c7-4b85-b57d-2c061598e85c".into());
    let pair = EntityId("0e3c33b8-8509-4c38-bdca-f398363163e1".into());
    assert!(
        writer
            .propose_tag(EVIDENCE, &tag, "Synthetic group")
            .is_err()
    );
    assert!(writer.propose_match(EVIDENCE, &pair, &a, &b).is_err());
    let read = db.reader();
    for id in [&tag, &pair] {
        assert!(read.slot_entity(id).unwrap().is_none());
        assert!(read.slot_history(id, 0, 10).unwrap().is_empty());
    }
    assert!(read.open_questions(0, 10).unwrap().is_empty());
}
