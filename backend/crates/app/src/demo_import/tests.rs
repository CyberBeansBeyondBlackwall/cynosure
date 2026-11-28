use std::{io::Write, path::Path};

use cynosure_plugin_channels::Inbound;
use zip::{ZipWriter, write::SimpleFileOptions};

use super::*;

const PROFILE: &str = "\u{feff}# Synthetic profile\r\n\r\nSecond line.\r\n";
const ORG_ROW: &str = "p1,Test Person,Reviewer,Owner,Lead\r\n";
const TASK_ROW: &str = "t1,\"Check, then\r\nreport\",Test Person,2031-01-02,open,external-note\r\n";
const EVENT: &str = concat!(
    "BEGIN:VEVENT\r\nUID:event-1\r\nDTSTART:20310102T123000\r\n",
    "DTEND:20310102T130000\r\nSUMMARY:Demo\\, sta\r\n tus\r\n",
    "ATTENDEE;CN=Test Person:mailto:tester@example.invalid\r\nEND:VEVENT\r\n",
);

pub(crate) fn archive(path: &Path, labels: &str, subject: &str, owner: &str) {
    archive_with_contact(path, labels, subject, owner, false);
}

pub(crate) fn archive_with_contact(
    path: &Path,
    labels: &str,
    subject: &str,
    owner: &str,
    confirmed: bool,
) {
    let tasks = format!(
        "id,task,owner,due,status,source\r\n{}",
        TASK_ROW.replace("Test Person", owner)
    );
    let org = if confirmed {
        "id,name,position,role_for_leader,reports_to,email\r\np1,Test Person,Reviewer,Owner,Lead,tester@example.invalid\r\n".into()
    } else {
        format!("id,name,position,role_for_leader,reports_to\r\n{ORG_ROW}")
    };
    let ics = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{EVENT}END:VCALENDAR\r\n");
    let inbox = format!(
        concat!(
            "id,category,received,from_name,expected_action,from_email,sender_role,to,subject,body,reason,extra\n",
            "m1,{}-cat,2031-01-02 11:12,Test Person,{}-act,tester@example.invalid,Owner,lead@example.invalid,{},\"line one\nline two\",{}-reason,{}-extra\n"
        ),
        labels, labels, subject, labels, labels
    );
    write_archive(path, &org, &tasks, &ics, Some(&inbox));
}

fn write_archive(path: &Path, org: &str, tasks: &str, ics: &str, inbox: Option<&str>) {
    let mut zip = ZipWriter::new(File::create(path).unwrap());
    for (name, text) in [
        ("leader_profile.md", PROFILE),
        ("calendar.ics", ics),
        ("org_structure.csv", org),
        ("tasks.csv", tasks),
    ]
    .into_iter()
    .chain(inbox.map(|text| ("inbox.csv", text)))
    {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

async fn snapshot(storage: &UserStorage) -> (Vec<(String, usize)>, usize) {
    let memory = storage.open_memory().unwrap().reader();
    let lengths = memory
        .find_slots(&[], None, 100)
        .unwrap()
        .into_iter()
        .map(|id| {
            assert!(uuid::Uuid::parse_str(&id.0).is_ok());
            let len = memory.slot_history(&id, 0, 100).unwrap().len();
            (id.0, len)
        })
        .collect();
    let mut channels = storage.open_channels().unwrap();
    mail::register(&mut channels).unwrap();
    let inbound = mail::reader(&channels, "test")
        .unwrap()
        .read_after(0, 100)
        .await
        .unwrap()
        .len();
    (lengths, inbound)
}

#[tokio::test]
async fn imports_originals_and_allowlisted_mail_without_appending_on_retry() {
    let temp = tempfile::tempdir().unwrap();
    let (path, db) = (
        temp.path().join("example.zip"),
        temp.path().join("user.sqlite"),
    );
    archive(&path, "first-sentinel", "Hello", "Test Person");
    let storage = UserStorage::new(&db, Arc::new(DemoClock::System)).unwrap();
    // Also works against an already initialized app database with this catalog.
    storage.open_memory().unwrap();
    let outcome = import(&path, &db).await.unwrap();
    assert_eq!(
        outcome.counts,
        Counts {
            people: 1,
            contacts: 1,
            tasks: 1,
            meetings: 1,
            mail: 1,
            linked_senders: 1,
            attendee_rows: 1,
            linked_attendees: 1,
            meetings_with_attendees: 1,
        }
    );
    assert!(!outcome.already_imported);
    let before = snapshot(&storage).await;
    let mut lengths: Vec<_> = before.0.iter().map(|(_, len)| *len).collect();
    lengths.sort_unstable();
    assert_eq!(lengths, [1, 1, 1, 2, 3]);
    assert_eq!(before.1, 1);

    let memory = storage.open_memory().unwrap().reader();
    for (id, original) in [
        (PROFILE_SOURCE, PROFILE),
        ("demo:calendar.ics:event-1", EVENT),
        ("demo:org_structure.csv:p1", ORG_ROW),
        ("demo:tasks.csv:t1", TASK_ROW),
    ] {
        assert_eq!(memory.source(id).unwrap().unwrap(), original);
    }
    let find = |name: &str, type_id: &str| {
        let ids = memory
            .find_slots(
                &[cynosure_memory_store::SlotFilter {
                    selector: cynosure_contract::slot::SlotSelector {
                        name: Some(name.try_into().unwrap()),
                        type_id: type_id.into(),
                    },
                    value: None,
                }],
                None,
                10,
            )
            .unwrap();
        assert_eq!(ids.len(), 1);
        ids[0].clone()
    };
    let task = find("assignment", "Assignment");
    let person = find("person", "Person");
    let links = memory.slot_links(&task, 10).unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].target, person);
    let mailbox = crate::web::entity_profile::sender(&memory, "demo:inbox.csv:m1")
        .unwrap()
        .unwrap();
    assert_ne!(
        person, mailbox,
        "same display name is not identity evidence"
    );
    let event = find("meeting", "Meeting");
    let links = memory.slot_links(&event, 10).unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].target, mailbox);
    assert!(
        crate::web::entity_profile::sender(&memory, "demo:inbox.csv:missing")
            .unwrap()
            .is_none()
    );
    let events = memory.slot_history(&task, 0, 10).unwrap();
    let assignment = events
        .iter()
        .flat_map(|e| &e.changes)
        .find(|c| c.name.as_str() == "assignment")
        .unwrap();
    let Value::Record(raw) = &assignment.after.as_ref().unwrap().slot.value else {
        panic!("assignment must be a record")
    };
    assert_eq!(raw["owner"], Value::EntityRef(person));
    let meeting = memory
        .slot_entity(&find("meeting", "Meeting"))
        .unwrap()
        .unwrap();
    let Value::Record(data) = &meeting.slots["meeting"].slot.value else {
        panic!("meeting must be a record")
    };
    assert_eq!(data["summary"], text("Demo, status"));
    assert_eq!(
        data["start"],
        Value::Time("2031-01-02T12:30:00+03:00".into())
    );

    let mut channels = storage.open_channels().unwrap();
    mail::register(&mut channels).unwrap();
    let reader = mail::reader(&channels, "test").unwrap();
    assert_eq!(reader.cursor().await.unwrap(), 0);
    let received = reader.read_after(0, 10).await.unwrap();
    let Inbound::Event {
        event,
        run,
        value: Value::Record(fields),
    } = &received[0].message
    else {
        panic!("expected typed mail record");
    };
    assert_eq!(event, mail::RECEIVED);
    assert!(run.is_none());
    let expected: BTreeSet<_> = [
        "id",
        "received",
        "from_name",
        "from_email",
        "sender_role",
        "to",
        "subject",
        "body",
    ]
    .into();
    assert_eq!(
        fields.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        expected.iter().copied().chain(["source"]).collect()
    );
    assert_eq!(fields["body"], text("line one\nline two"));
    let Value::Text(source) = &fields["source"] else {
        panic!("expected source ID");
    };
    let provenance = memory.source(source).unwrap().unwrap();
    let keys: BTreeMap<String, String> = serde_json::from_str(&provenance).unwrap();
    assert_eq!(
        keys.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        expected
    );
    assert!(!provenance.contains("first-sentinel"));

    assert!(import(&path, &db).await.unwrap().already_imported);
    archive(&path, "changed-sentinel", "Hello", "Test Person");
    assert!(import(&path, &db).await.unwrap().already_imported);
    archive(&path, "changed-sentinel", "Changed", "Test Person");
    assert!(import(&path, &db).await.is_err());
    assert_eq!(snapshot(&storage).await, before);
    drop(memory);
    for entry in fs::read_dir(temp.path()).unwrap().flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with("user.sqlite")
        {
            let bytes = fs::read(entry.path()).unwrap();
            for forbidden in [
                "category",
                "expected_action",
                "reason",
                "first-sentinel",
                "changed-sentinel",
            ] {
                assert!(
                    !bytes
                        .windows(forbidden.len())
                        .any(|w| w == forbidden.as_bytes())
                );
            }
        }
    }
}

#[tokio::test]
async fn rejects_malformed_input_without_db_and_fails_closed_after_partial_writes() {
    let temp = tempfile::tempdir().unwrap();
    let (path, db) = (
        temp.path().join("example.zip"),
        temp.path().join("user.sqlite"),
    );
    archive(&path, "sentinel", "Hello", "Unknown");
    assert!(import(&path, &db).await.is_err());
    assert!(!db.exists());

    archive(&path, "sentinel", "Hello", "Test Person");
    let plan = Plan::load(&path).unwrap();
    let storage = UserStorage::new(&db, Arc::new(DemoClock::System)).unwrap();
    let memory = storage.open_memory().unwrap();
    memory.put_source(STARTED, "previous-start").unwrap();
    let change = plan.changes.into_iter().next().unwrap();
    memory
        .put_source(&change.source, &plan.sources[&change.source])
        .unwrap();
    change.write(&memory).unwrap();
    let endpoint = mail::register(&mut storage.open_channels().unwrap()).unwrap();
    endpoint
        .publish_event(mail::RECEIVED.into(), None, plan.inbound[0].clone())
        .await
        .unwrap();
    let before = snapshot(&storage).await;
    assert_eq!(import(&path, &db).await.unwrap_err().to_string(), RECOVERY);
    assert_eq!(snapshot(&storage).await, before);
    assert!(
        !import(&path, &temp.path().join("fresh.sqlite"))
            .await
            .unwrap()
            .already_imported
    );
}

fn replay_archive(path: &Path, inbox: Option<&str>) {
    write_archive(
        path,
        &format!("id,name,position,role_for_leader,reports_to\r\n{ORG_ROW}"),
        &format!("id,task,owner,due,status,source\r\n{TASK_ROW}"),
        &format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{EVENT}END:VCALENDAR\r\n"),
        inbox,
    );
}

const REPLAY_MAIL: &str = concat!(
    "id,received,from_name,from_email,sender_role,to,subject,body,category,expected_action,reason\n",
    "too-late,2031-12-10 00:00,X,future@example.invalid,Owner,lead,Future,Future body,GOLD-cat,GOLD-act,GOLD-reason\n",
    "b,2031-12-07 00:00,X,x@example.invalid,Owner,lead,Subject,\"  same,\r\nbody  \",GOLD-cat,GOLD-act,GOLD-reason\n",
    "end,2031-12-09 23:59,Y,y@example.invalid,Owner,lead,End,End body,GOLD-cat,GOLD-act,GOLD-reason\n",
    "too-soon,2031-12-06 23:59,X,x@example.invalid,Owner,lead,Early,Early body,GOLD-cat,GOLD-act,GOLD-reason\n",
    "a,2031-12-07 00:00,X,x@example.invalid,Owner,lead,Subject,\"  same,\r\nbody  \",GOLD-cat,GOLD-act,GOLD-reason\n",
    "middle,2031-12-07 00:01,M,m@example.invalid,Owner,lead,Middle,Middle body,GOLD-cat,GOLD-act,GOLD-reason\n",
);

#[tokio::test]
async fn static_bootstrap_does_not_need_inbox_and_uses_normal_validation() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let archive = temp.path().join("static.zip");
    let db = temp.path().join("static.sqlite");
    let storage = UserStorage::new(&db, Arc::new(DemoClock::System))?;
    replay_archive(&archive, None);
    let imported = import_static_with_storage(&archive, &storage).await?;
    assert_eq!(
        (
            imported.counts.people,
            imported.counts.tasks,
            imported.counts.meetings
        ),
        (1, 1, 1)
    );
    assert_eq!(
        (imported.counts.mail, imported.counts.linked_senders),
        (0, 0)
    );
    let memory = storage.open_memory()?.reader();
    assert_eq!(memory.source(PROFILE_SOURCE)?.as_deref(), Some(PROFILE));
    assert_eq!(
        memory.source("demo:tasks.csv:t1")?.as_deref(),
        Some(TASK_ROW)
    );
    assert_eq!(
        memory.source("demo:org_structure.csv:p1")?.as_deref(),
        Some(ORG_ROW)
    );
    assert_eq!(
        memory.source("demo:calendar.ics:event-1")?.as_deref(),
        Some(EVENT)
    );
    let before = snapshot(&storage).await;
    assert_eq!(before.1, 0);
    assert!(
        import_static_with_storage(&archive, &storage)
            .await?
            .already_imported
    );
    assert_eq!(snapshot(&storage).await, before);
    replay_archive(&archive, Some(REPLAY_MAIL));
    assert!(import(&archive, &db).await.is_err());
    assert_eq!(snapshot(&storage).await, before);
    Ok(())
}

#[tokio::test]
async fn chronological_replay_keeps_later_originals_out_of_db_and_resumes() -> Result<()> {
    use time::macros::{date, datetime};

    let temp = tempfile::tempdir()?;
    let archive = temp.path().join("replay.zip");
    let storage = UserStorage::new(
        temp.path().join("replay.sqlite"),
        Arc::new(DemoClock::System),
    )?;
    replay_archive(&archive, Some(REPLAY_MAIL));
    let dates = date!(2031 - 12 - 07)..=date!(2031 - 12 - 09);
    assert!(ReplayIntake::open(&archive, &storage, dates.clone()).is_err());
    import_static_with_storage(&archive, &storage).await?;
    let memory = storage.open_memory()?.reader();
    let mut channels = storage.open_channels()?;
    mail::register(&mut channels)?;
    let ingress = mail::reader(&channels, "replay-test")?;
    let raw = rusqlite::Connection::open(&storage.path)?;
    let raw_sources = || -> Result<Vec<String>> {
        Ok(raw
            .prepare("SELECT id FROM memory_source WHERE id LIKE 'demo:inbox.csv:%' ORDER BY id")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    };
    let mut replay = ReplayIntake::open(&archive, &storage, dates.clone())?;
    assert!(ReplayIntake::open(&archive, &storage, dates.clone()).is_err());
    assert!(raw_sources()?.is_empty());
    assert!(ingress.read_after(0, 10).await?.is_empty());
    assert_eq!(replay.last_released()?, None);

    let mut cursor = 0;
    let mut originals = Vec::new();
    let ordered = ["a", "b", "middle", "end"];
    for (index, (id, at)) in [
        ("a", datetime!(2031-12-07 0:00 +03:00)),
        ("b", datetime!(2031-12-07 0:00 +03:00)),
        ("middle", datetime!(2031-12-07 0:01 +03:00)),
        ("end", datetime!(2031-12-09 23:59 +03:00)),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(replay.next_received_at()?, Some(at));
        for future in ordered[index..]
            .iter()
            .copied()
            .chain(["too-late", "too-soon"])
        {
            assert_eq!(memory.source(&source_id("inbox.csv", future))?, None);
        }
        let receipt = replay.release_next()?.unwrap();
        assert_eq!(receipt.archive_id, id);
        assert_eq!(receipt.received_at, at);
        let rows = ingress.read_after(cursor, 10).await?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].sequence, receipt.sequence);
        let Inbound::Event {
            event,
            run: None,
            value: Value::Record(fields),
        } = &rows[0].message
        else {
            panic!("expected normal typed ingress event");
        };
        assert_eq!(event, mail::RECEIVED);
        assert_eq!(fields.len(), mail::INPUT_FIELDS.len() + 1);
        assert_eq!(fields["id"], text(id));
        assert_eq!(fields["received"], timestamp(at)?);
        let source = source_id("inbox.csv", id);
        assert_eq!(fields["source"], text(&source));
        let original = memory.source(&source)?.unwrap();
        let allowed: BTreeMap<String, String> = serde_json::from_str(&original)?;
        assert_eq!(allowed.len(), mail::INPUT_FIELDS.len());
        assert!(!original.contains("GOLD"));
        assert_eq!(allowed["id"], id);
        if index < 2 {
            assert_eq!(allowed["body"], "  same,\r\nbody  ");
            assert_eq!(fields["body"], text(&allowed["body"]));
        }
        originals.push(source);
        originals.sort_unstable();
        assert_eq!(raw_sources()?, originals);
        cursor = receipt.sequence;
        // A producer restart does not rewind delivery or advance the ingress reader.
        drop(replay);
        replay = ReplayIntake::open(&archive, &storage, dates.clone())?;
        assert_eq!(replay.last_released()?, Some(receipt));
        assert_eq!(ingress.cursor().await?, 0);
    }
    assert_eq!(replay.next_received_at()?, None);
    assert_eq!(replay.release_next()?, None);
    assert_eq!(ingress.read_after(0, 10).await?.len(), 4);
    assert_eq!(memory.source(&source_id("inbox.csv", "too-late"))?, None);
    drop(replay);
    assert!(
        ReplayIntake::open(
            &archive,
            &storage,
            date!(2031 - 12 - 07)..=date!(2031 - 12 - 10)
        )
        .is_err()
    );
    replay_archive(
        &archive,
        Some(&REPLAY_MAIL.replace("Middle body", "changed")),
    );
    assert!(ReplayIntake::open(&archive, &storage, dates).is_err());
    Ok(())
}

#[tokio::test]
async fn release_retries_current_source_after_event_transaction_rolls_back() -> Result<()> {
    use time::macros::date;

    let temp = tempfile::tempdir()?;
    let archive = temp.path().join("recovery.zip");
    replay_archive(&archive, Some(REPLAY_MAIL));
    let storage = UserStorage::new(
        temp.path().join("recovery.sqlite"),
        Arc::new(DemoClock::System),
    )?;
    import_static_with_storage(&archive, &storage).await?;
    let dates = date!(2031 - 12 - 07)..=date!(2031 - 12 - 09);
    let mut replay = ReplayIntake::open(&archive, &storage, dates.clone())?;
    let raw = rusqlite::Connection::open(&storage.path)?;
    raw.execute_batch(
        "CREATE TRIGGER test_stop_replay BEFORE UPDATE ON demo_mail_replay_v1
         BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END;",
    )?;
    assert!(replay.release_next().is_err());
    assert_eq!(replay.last_released()?, None);
    let memory = storage.open_memory()?.reader();
    assert!(memory.source("demo:inbox.csv:a")?.is_some());
    assert_eq!(memory.source("demo:inbox.csv:b")?, None);
    let mut channels = storage.open_channels()?;
    mail::register(&mut channels)?;
    let ingress = mail::reader(&channels, "failure-test")?;
    assert!(ingress.read_after(0, 10).await?.is_empty());
    drop(replay);
    raw.execute_batch("DROP TRIGGER test_stop_replay;")?;
    let mut replay = ReplayIntake::open(&archive, &storage, dates)?;
    let receipt = replay.release_next()?.unwrap();
    assert_eq!(receipt.archive_id, "a");
    assert_eq!(ingress.read_after(0, 10).await?.len(), 1);
    assert_eq!(replay.last_released()?, Some(receipt));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chronological_ingestion_bootstraps_drains_and_resumes() -> Result<()> {
    use cynosure_contract::think::ThinkRequest;
    use cynosure_llm_client::{
        MemoryTool, ModelStep, Step, StepFuture, ToolCall, ToolMode, ToolTurn,
    };
    use std::sync::Mutex;

    #[derive(Default)]
    struct Model(Mutex<Vec<String>>);
    impl ModelStep for Model {
        fn step<'a>(
            &'a self,
            request: &'a ThinkRequest,
            history: &'a [ToolTurn],
            _: ToolMode,
        ) -> StepFuture<'a> {
            Box::pin(async move {
                let Value::Record(event) = &request.inputs["event"] else {
                    panic!("event record")
                };
                let Value::Text(mail_id) = &event["id"] else {
                    panic!("mail id")
                };
                assert!(!format!("{event:?}").contains("GOLD-"));
                let manager_only = mail_id == "middle";
                if history.is_empty() {
                    self.0.lock().unwrap().push(mail_id.clone());
                    return Ok(Step::Calls(vec![ToolCall {
                        id: "future".into(),
                        tool: MemoryTool::ReadSource {
                            id: if manager_only {
                                "demo:inbox.csv:middle"
                            } else if mail_id == "end" {
                                "demo:inbox.csv:too-late"
                            } else {
                                "demo:inbox.csv:end"
                            }
                            .into(),
                        },
                    }]));
                }
                let result = &history[0][0].output["result"];
                assert_eq!(result.is_null(), !manager_only);
                assert!(!result.to_string().contains("GOLD-"));
                let text = |s: &str| Value::Text(s.into());
                Ok(Step::Final(Value::Record(
                    [
                        ("summary".into(), text("Synthetic request")),
                        ("links".into(), Value::List(vec![])),
                        ("card".into(), Value::Optional(None)),
                        (
                            "intent".into(),
                            Value::Record(
                                [
                                    (
                                        "kind".into(),
                                        text(if manager_only {
                                            "manager_reply"
                                        } else {
                                            "record"
                                        }),
                                    ),
                                    (
                                        "message".into(),
                                        text(if manager_only {
                                            "Only the manager can give the personal answer."
                                        } else {
                                            ""
                                        }),
                                    ),
                                    (
                                        "reference".into(),
                                        Value::Optional(
                                            manager_only
                                                .then(|| Box::new(text("demo:inbox.csv:middle"))),
                                        ),
                                    ),
                                ]
                                .into(),
                            ),
                        ),
                    ]
                    .into(),
                )))
            })
        }
    }

    std::fs::create_dir_all("tmp")?;
    let temp = tempfile::tempdir_in("tmp")?;
    let archive = temp.path().join("archive.zip");
    let db = temp.path().join("mail.sqlite");
    replay_archive(&archive, Some(&REPLAY_MAIL.replace("2031-", "2026-")));
    let model = Arc::new(Model::default());
    let report =
        crate::triage::replay::run_with_repeat_visibility(&archive, &db, model.clone(), 3, true)
            .await?;
    let visibility = report.repeat_visibility.as_ref().unwrap();
    assert_eq!(visibility.len(), 4);
    assert!(
        visibility
            .iter()
            .all(|row| row.outcome == crate::triage::replay::VisibilityOutcome::Other)
    );
    assert_eq!(report.letters_released, 4);
    assert!(!report.resumed);
    assert_eq!(&*model.0.lock().unwrap(), &["a", "b", "middle", "end"]);
    let report =
        crate::triage::replay::run_with_repeat_visibility(&archive, &db, model.clone(), 3, true)
            .await?;
    assert_eq!(report.repeat_visibility, Some(vec![]));
    assert_eq!(report.letters_released, 0);
    assert!(report.resumed);
    assert_eq!(model.0.lock().unwrap().len(), 4);
    let conn = rusqlite::Connection::open(db)?;
    let tasks: i64 = conn.query_row(
        "SELECT count(*) FROM todo_item WHERE source='demo:inbox.csv:middle'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(tasks, 1);
    let metered: i64 = conn.query_row("SELECT count(*) FROM mail_ingestion_attempt_v1 WHERE status='accepted' AND elapsed_ms >= 0 AND json_array_length(turns)=2 AND json_type(turns,'$[0].usage')='null'", [], |r| r.get(0))?;
    assert_eq!(metered, 4);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn frontier_recovery_is_opt_in_and_resumes_one_reserved_run() -> Result<()> {
    use crate::triage::replay::{retry_frontier, run};
    use cynosure_contract::{channel::RunId, think::ThinkRequest};
    use cynosure_llm_client::{ModelStep, Step, StepFuture, ThinkError, ToolMode, ToolTurn};
    use rusqlite::Connection;
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    };

    #[derive(Default)]
    struct Model(Mutex<Vec<(String, RunId)>>, AtomicBool);
    impl ModelStep for Model {
        fn step<'a>(
            &'a self,
            request: &'a ThinkRequest,
            _: &'a [ToolTurn],
            _: ToolMode,
        ) -> StepFuture<'a> {
            Box::pin(async move {
                let Value::Record(event) = &request.inputs["event"] else {
                    panic!("event")
                };
                let Value::Text(id) = &event["id"] else {
                    panic!("id")
                };
                let run = &request.invocation.run;
                self.0.lock().unwrap().push((id.clone(), run.clone()));
                if id == "b"
                    && (!run.0.starts_with("mail-recovery-v1:") || self.1.load(Ordering::Relaxed))
                {
                    return Err(ThinkError::InvalidToolCall);
                }
                let (kind, message) = if id == "b" {
                    ("decision", "Approve the synthetic request?")
                } else {
                    ("record", "")
                };
                Ok(Step::Final(Value::Record(
                    [
                        ("summary".into(), text("Synthetic request")),
                        ("links".into(), Value::List(vec![])),
                        (
                            "card".into(),
                            crate::triage::mail_card::fixture_card(
                                (kind == "decision").then_some("Согласовать аренду зала?"),
                            ),
                        ),
                        (
                            "intent".into(),
                            Value::Record(
                                [
                                    ("kind".into(), text(kind)),
                                    ("message".into(), text(message)),
                                    ("reference".into(), Value::Optional(None)),
                                ]
                                .into(),
                            ),
                        ),
                    ]
                    .into(),
                )))
            })
        }
    }

    fs::create_dir_all("tmp")?;
    let dir = tempfile::tempdir_in("tmp")?;
    let archive = dir.path().join("replay.zip");
    let db = dir.path().join("replay.sqlite");
    let csv = REPLAY_MAIL.replace("end,2031-12-09", "end,2031-12-10");
    replay_archive(&archive, Some(&csv.replace("2031-", "2026-")));
    let model = Arc::new(Model::default());
    assert!(
        retry_frontier(&archive, &db, "b", model.clone(), 3)
            .await
            .is_err()
    );
    assert!(!db.exists());
    assert!(run(&archive, &db, model.clone(), 3).await.is_err());
    let conn = Connection::open(&db)?;
    let count = |sql: &str| -> Result<i64> { Ok(conn.query_row(sql, [], |r| r.get(0))?) };
    let original: RunId = model.0.lock().unwrap().last().unwrap().1.clone();
    let checkpoint = || -> Result<(i64, String)> {
        Ok(conn.query_row(
            "SELECT revision,state FROM checkpoints WHERE run=?1",
            [&original.0],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    };
    let before = checkpoint()?;
    let unchanged_frontier = || -> Result<()> {
        assert_eq!(checkpoint()?, before);
        assert_eq!(count("SELECT released FROM demo_mail_replay_v1")?, 2);
        assert_eq!(count("SELECT last_sequence FROM demo_mail_replay_v1")?, 2);
        assert_eq!(
            count("SELECT sequence FROM cursors WHERE plugin='mail' AND direction='inbound'")?,
            2
        );
        assert_eq!(
            count("SELECT count(*) FROM messages WHERE plugin='mail' AND direction='inbound'")?,
            2
        );
        assert_eq!(
            count("SELECT count(*) FROM memory_source WHERE id='demo:inbox.csv:middle'")?,
            0
        );
        Ok(())
    };
    unchanged_frontier()?;
    assert!(run(&archive, &db, model.clone(), 3).await.is_err());
    assert!(
        retry_frontier(&archive, &db, "a", model.clone(), 3)
            .await
            .is_err()
    );
    assert!(
        retry_frontier(&archive, &db, "middle", model.clone(), 3)
            .await
            .is_err()
    );
    let storage = UserStorage::new(&db, Arc::new(DemoClock::System))?;
    let host = crate::UserHost::open_ingestion(&storage, model.clone(), 3)?;
    assert!(
        retry_frontier(&archive, &db, "b", model.clone(), 3)
            .await
            .is_err()
    );
    // Even the exact journal event cannot be analyzed by a forged manual run.
    let event = crate::triage::ingest::recovery::inbound(&host, 2)
        .await?
        .unwrap();
    let mut flow = crate::triage::ingest::flow();
    flow.trigger = cynosure_contract::flow::Trigger::Manual;
    let forged = RunId("mail-recovery-v1:unreserved".into());
    host.start(
        forged.clone(),
        flow,
        cynosure_flow_executor::Start::Manual([("event".into(), Value::Record(event))].into()),
    )
    .await?;
    for _ in 0..32 {
        host.poll_run(&forged).await?;
        host.dispatch_triage().await?;
    }
    assert!(matches!(
        host.status(&forged).await?,
        cynosure_flow_executor::Status::Failed { .. }
    ));
    drop(host);
    assert_eq!(count("SELECT count(*) FROM mail_ingestion_recovery_v1")?, 0);
    let claim = "SELECT count(*) FROM mail_ingestion_recovery_v1";
    // Fail closed on a mismatched ingestion fingerprint and an exhausted budget.
    conn.execute_batch(
        "UPDATE mail_ingestion_v1 SET fingerprint='x'||fingerprint WHERE source='demo:inbox.csv:b'",
    )?;
    assert!(
        retry_frontier(&archive, &db, "b", model.clone(), 3)
            .await
            .is_err()
    );
    conn.execute_batch("UPDATE mail_ingestion_v1 SET fingerprint=substr(fingerprint,2) WHERE source='demo:inbox.csv:b';
        INSERT INTO mail_ingestion_attempt_v1(id, source, status) VALUES (99,'demo:inbox.csv:b','interrupted')")?;
    assert!(
        retry_frontier(&archive, &db, "b", model.clone(), 3)
            .await
            .is_err()
    );
    conn.execute_batch("DELETE FROM mail_ingestion_attempt_v1 WHERE id=99")?;
    assert_eq!(count(claim)?, 0);
    assert_eq!(model.0.lock().unwrap().len(), 2); // The typed fake reports a terminal decode error.

    // Force a restart after reservation but before checkpoint creation.
    conn.execute_batch("CREATE TRIGGER stop_manual BEFORE INSERT ON checkpoints
        WHEN NEW.run LIKE 'mail-recovery-v1:%' BEGIN SELECT RAISE(ABORT,'test checkpoint interrupt'); END")?;
    assert!(
        retry_frontier(&archive, &db, "b", model.clone(), 3)
            .await
            .is_err()
    );
    assert_eq!(count(claim)?, 1);
    unchanged_frontier()?;
    let retry: String = conn.query_row("SELECT run FROM mail_ingestion_recovery_v1", [], |r| {
        r.get(0)
    })?;
    assert_eq!(
        count(
            "SELECT count(*) FROM checkpoints c JOIN mail_ingestion_recovery_v1 r ON c.run=r.run"
        )?,
        0
    );
    assert!(crate::UserHost::open_ingestion(&storage, model.clone(), 3).is_err());
    conn.execute(
        "UPDATE checkpoints SET revision=revision+1 WHERE run=?1",
        [&original.0],
    )?;
    assert!(
        retry_frontier(&archive, &db, "b", model.clone(), 3)
            .await
            .is_err()
    );
    conn.execute(
        "UPDATE checkpoints SET revision=revision-1 WHERE run=?1",
        [&original.0],
    )?;
    conn.execute_batch(
        "DROP TRIGGER stop_manual;
        CREATE TRIGGER stop_applied BEFORE UPDATE ON mail_ingestion_v1
        WHEN NEW.source='demo:inbox.csv:b' AND NEW.status='applied'
        BEGIN SELECT RAISE(ABORT,'test effect interruption'); END",
    )?;
    // Plan and first effect persist, but the applied bit and checkpoint do not settle.
    assert!(
        retry_frontier(&archive, &db, "b", model.clone(), 3)
            .await
            .is_err()
    );
    unchanged_frontier()?;
    assert_eq!(
        count(
            "SELECT count(*) FROM mail_ingestion_v1 WHERE source='demo:inbox.csv:b' AND status='planned' AND plan IS NOT NULL"
        )?,
        1
    );
    assert!(run(&archive, &db, model.clone(), 3).await.is_err());
    let writes = || count("SELECT count(*) FROM memory_event WHERE source='demo:inbox.csv:b'");
    let after_effect = writes()?;
    conn.execute_batch(
        "DROP TRIGGER stop_applied;
        CREATE TRIGGER stop_settled BEFORE UPDATE ON mail_ingestion_recovery_v1
        WHEN NEW.settled=1 BEGIN SELECT RAISE(ABORT,'test settlement interruption'); END",
    )?;
    assert!(
        retry_frontier(&archive, &db, "b", model.clone(), 3)
            .await
            .is_err()
    );
    assert!(run(&archive, &db, model.clone(), 3).await.is_err());
    assert_eq!(writes()?, after_effect);
    conn.execute_batch("DROP TRIGGER stop_settled")?;
    let report = retry_frontier(&archive, &db, "b", model.clone(), 3).await?;
    assert_eq!(report.letters_released, 0);
    assert_eq!(report.open_mail_authorities, 1);
    unchanged_frontier()?;
    assert!(
        retry_frontier(&archive, &db, "b", model.clone(), 3)
            .await
            .is_err()
    );
    assert_eq!(
        count(
            "SELECT count(*) FROM mail_ingestion_attempt_v1 WHERE source='demo:inbox.csv:b' AND status IN ('failed','accepted') AND elapsed_ms IS NOT NULL AND turns IS NOT NULL"
        )?,
        2
    );
    assert_eq!(
        count("SELECT count(*) FROM mail_ingestion_recovery_v1 WHERE settled=1")?,
        1
    );
    assert_eq!(writes()?, after_effect);
    assert_eq!(after_effect, 1);
    {
        let host = crate::UserHost::open_ingestion(&storage, model.clone(), 3)?;
        let decisions = host.list_mail_decisions_before(10, 3, i64::MAX).await?;
        let [hold] = decisions.as_slice() else {
            panic!("one recovered mail decision")
        };
        assert_eq!(hold.exact_ref.invocation().run.0, retry);
        assert_eq!(hold.original.letter_source, "demo:inbox.csv:b");
        let at = DemoClock::fixed_rfc3339("2026-12-06T21:00:00Z")?;
        assert_eq!(
            hold.original.original_received_at,
            cynosure_contract::clock::Clock::now_ms(&at)
        );
        assert!(
            host.list_mail_decisions_before(10, 2, i64::MAX)
                .await?
                .is_empty()
        );
        assert!(
            host.list_mail_decisions_before(10, 3, hold.original.original_received_at - 1)
                .await?
                .is_empty()
        );
    }
    assert_eq!(
        run(&archive, &db, model.clone(), 3).await?.letters_released,
        1
    );
    assert!(
        retry_frontier(&archive, &db, "middle", model.clone(), 3)
            .await
            .is_err()
    );
    assert_eq!(
        model
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        ["a", "b", "b", "middle"]
    );
    assert_eq!(checkpoint()?, before);
    // A second terminal failure is not another interruption or an invitation
    // to spend a third research attempt; neither command can advance it.
    let second_db = dir.path().join("second-failure.sqlite");
    let failing = Arc::new(Model::default());
    failing.1.store(true, Ordering::Relaxed);
    assert!(run(&archive, &second_db, failing.clone(), 3).await.is_err());
    assert!(
        retry_frontier(&archive, &second_db, "b", failing.clone(), 3)
            .await
            .is_err()
    );
    assert!(
        retry_frontier(&archive, &second_db, "b", failing.clone(), 3)
            .await
            .is_err()
    );
    assert!(run(&archive, &second_db, failing.clone(), 3).await.is_err());
    assert_eq!(failing.0.lock().unwrap().len(), 3);
    let second = Connection::open(second_db)?;
    assert_eq!(
        second.query_row("SELECT released FROM demo_mail_replay_v1", [], |r| r
            .get::<_, u32>(0))?,
        2
    );
    assert_eq!(second.query_row("SELECT count(*) FROM mail_ingestion_attempt_v1 WHERE source='demo:inbox.csv:b' AND status='failed'", [], |r| r.get::<_, u32>(0))?, 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replay_reports_chat_failure_and_resumes_the_pending_hold_once() -> Result<()> {
    use crate::{MailDrainError, MailDrainKind, MailDrainStage, triage::replay::run};
    use cynosure_contract::think::ThinkRequest;
    use cynosure_llm_client::{ModelStep, Step, StepFuture, ToolMode, ToolTurn};
    use rusqlite::Connection;
    use std::{error::Error as _, path::PathBuf, sync::Mutex};

    struct Model {
        db: PathBuf,
        letters: Mutex<Vec<String>>,
    }

    fn projections(db: &Connection) -> rusqlite::Result<i64> {
        db.query_row(
            "SELECT count(*) FROM chat_publication WHERE source LIKE 'decision/%'",
            [],
            |r| r.get(0),
        )
    }

    const PRIVATE_ERROR: &str = "synthetic private diagnostic payload";
    const FRONTIER_ID: &str = "synthetic-private-frontier-id";
    impl ModelStep for Model {
        fn step<'a>(
            &'a self,
            request: &'a ThinkRequest,
            _: &'a [ToolTurn],
            _: ToolMode,
        ) -> StepFuture<'a> {
            Box::pin(async move {
                let Value::Record(event) = &request.inputs["event"] else {
                    panic!("event record")
                };
                let Value::Text(id) = &event["id"] else {
                    panic!("mail id")
                };
                self.letters.lock().unwrap().push(id.clone());
                let hold = id == FRONTIER_ID;
                let db = Connection::open(&self.db).unwrap();
                if hold {
                    // Install the fault before the plan is accepted, but trigger
                    // it only on the later decision projection write.
                    db.execute_batch(&format!(
                        "CREATE TRIGGER stop_projection BEFORE INSERT ON chat_publication
                         WHEN NEW.source LIKE 'decision/%'
                         BEGIN SELECT RAISE(ABORT, '{PRIVATE_ERROR}'); END;"
                    ))
                    .unwrap();
                } else if id == "middle" {
                    assert_eq!(projections(&db).unwrap(), 1);
                }
                Ok(Step::Final(Value::Record(
                    [
                        ("summary".into(), text("Synthetic request")),
                        ("links".into(), Value::List(vec![])),
                        (
                            "card".into(),
                            crate::triage::mail_card::fixture_card(
                                hold.then_some("Согласовать аренду зала?"),
                            ),
                        ),
                        (
                            "intent".into(),
                            Value::Record(
                                [
                                    (
                                        "kind".into(),
                                        text(if hold { "decision" } else { "record" }),
                                    ),
                                    (
                                        "message".into(),
                                        text(if hold {
                                            "Approve a synthetic request?"
                                        } else {
                                            ""
                                        }),
                                    ),
                                    ("reference".into(), Value::Optional(None)),
                                ]
                                .into(),
                            ),
                        ),
                    ]
                    .into(),
                )))
            })
        }
    }

    fs::create_dir_all("tmp")?;
    let dir = tempfile::tempdir_in("tmp")?;
    let archive = dir.path().join("synthetic.zip");
    let db = dir.path().join("synthetic.sqlite");
    // Make the held letter second, so the diagnostic ordinal cannot be
    // confused with this invocation's number of successfully drained letters.
    let csv = REPLAY_MAIL
        .replace("2031-", "2026-")
        .replace("b,2026-", &format!("{FRONTIER_ID},2026-"));
    replay_archive(&archive, Some(&csv));
    let model = Arc::new(Model {
        db: db.clone(),
        letters: Mutex::default(),
    });

    for boundary in ["PostRelease", "PreviousFrontier"] {
        let error = run(&archive, &db, model.clone(), 3).await.unwrap_err();
        let expected = format!(
            "mail replay stopped before the next release: boundary={boundary} ordinal=2 release_committed=true stage=ChatSync kind=DatabaseConstraint"
        );
        assert_eq!(error.to_string(), expected);
        assert_eq!(format!("{error:?}"), expected);
        let drain = error
            .source()
            .unwrap()
            .downcast_ref::<MailDrainError>()
            .unwrap();
        assert_eq!(drain.stage, MailDrainStage::ChatSync);
        assert_eq!(drain.kind, MailDrainKind::DatabaseConstraint);
        assert!(drain.source().is_none());
        assert!(!expected.contains(PRIVATE_ERROR));
        assert!(!expected.contains(FRONTIER_ID));

        let conn = Connection::open(&db)?;
        let count = |query| conn.query_row(query, [], |r| r.get::<_, i64>(0));
        assert_eq!(count("SELECT released FROM demo_mail_replay_v1")?, 2);
        assert_eq!(
            count("SELECT count(*) FROM messages WHERE plugin='mail' AND direction='inbound'")?,
            2
        );
        assert_eq!(
            count("SELECT count(*) FROM mail_ingestion_v1 WHERE status='applied'")?,
            2
        );
        assert_eq!(
            count("SELECT count(*) FROM mail_ingestion_attempt_v1 WHERE status='accepted'")?,
            2
        );
        assert_eq!(projections(&conn)?, 0);
        assert_eq!(&*model.letters.lock().unwrap(), &["a", FRONTIER_ID]);
    }

    let conn = Connection::open(&db)?;
    conn.execute_batch("DROP TRIGGER stop_projection")?;
    for expected_new in [2, 0] {
        let report = run(&archive, &db, model.clone(), 3).await?;
        assert!(report.resumed);
        assert_eq!(report.letters_released, expected_new);
        assert_eq!(report.open_mail_authorities, 1);
        assert_eq!(projections(&conn)?, 1);
        assert_eq!(
            &*model.letters.lock().unwrap(),
            &["a", FRONTIER_ID, "middle", "end"]
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chronological_ingestion_settles_past_long_shared_reply_history() -> Result<()> {
    use cynosure_contract::think::ThinkRequest;
    use cynosure_llm_client::{ModelStep, Step, StepFuture, ToolMode, ToolTurn};
    use std::{
        fmt::Write,
        sync::atomic::{AtomicUsize, Ordering},
    };

    #[derive(Default)]
    struct RecordEveryLetter(AtomicUsize);
    impl ModelStep for RecordEveryLetter {
        fn step<'a>(
            &'a self,
            _: &'a ThinkRequest,
            _: &'a [ToolTurn],
            _: ToolMode,
        ) -> StepFuture<'a> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Box::pin(async {
                Ok(Step::Final(Value::Record(
                    [
                        (
                            "summary".into(),
                            Value::Text("Synthetic archive notice".into()),
                        ),
                        ("links".into(), Value::List(vec![])),
                        ("card".into(), Value::Optional(None)),
                        (
                            "intent".into(),
                            Value::Record(
                                [
                                    ("kind".into(), Value::Text("record".into())),
                                    ("message".into(), Value::Text(String::new())),
                                    ("reference".into(), Value::Optional(None)),
                                ]
                                .into(),
                            ),
                        ),
                    ]
                    .into(),
                )))
            })
        }
    }

    const LETTERS: usize = 48;
    let mut csv = format!("{}\n", REPLAY_MAIL.lines().next().unwrap());
    for minute in 0..LETTERS {
        writeln!(
            csv,
            "letter-{minute:02},2026-12-07 08:{minute:02},X,x@example.invalid,Owner,lead,Notice,Notice {minute:02},GOLD-cat,GOLD-act,GOLD-reason"
        )?;
    }
    std::fs::create_dir_all("tmp")?;
    let temp = tempfile::tempdir_in("tmp")?;
    let archive = temp.path().join("archive.zip");
    let db = temp.path().join("mail.sqlite");
    replay_archive(&archive, Some(&csv));
    let model = Arc::new(RecordEveryLetter::default());
    let report = crate::triage::replay::run(&archive, &db, model.clone(), 3).await?;
    assert_eq!(report.letters_released, LETTERS);
    let resumed = crate::triage::replay::run(&archive, &db, model.clone(), 3).await?;
    assert!(resumed.resumed);
    assert_eq!(resumed.letters_released, 0);
    assert!(
        serde_json::to_value(&resumed)?
            .get("repeat_visibility")
            .is_none()
    );
    assert_eq!(model.0.load(Ordering::Relaxed), LETTERS);
    let conn = rusqlite::Connection::open(db)?;
    let applied: i64 = conn.query_row(
        "SELECT count(*) FROM mail_ingestion_v1 WHERE status='applied'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(applied, LETTERS as i64);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn regular_day_runs_accepted_mail_scenarios_without_proposals() -> Result<()> {
    use cynosure_contract::think::ThinkRequest;
    use cynosure_llm_client::{ModelStep, Step, StepFuture, ToolMode, ToolTurn};

    struct Classify;
    impl ModelStep for Classify {
        fn step<'a>(
            &'a self,
            request: &'a ThinkRequest,
            _: &'a [ToolTurn],
            _: ToolMode,
        ) -> StepFuture<'a> {
            Box::pin(async move {
                let Value::Record(event) = &request.inputs["event"] else {
                    panic!("expected mail event");
                };
                let kind = if event["id"] == text("end") {
                    "collect_status"
                } else {
                    "archive_newsletter"
                };
                Ok(Step::Final(Value::Record(
                    [
                        ("summary".into(), text("Synthetic update")),
                        ("links".into(), Value::List(vec![])),
                        ("card".into(), Value::Optional(None)),
                        (
                            "intent".into(),
                            Value::Record(
                                [
                                    ("kind".into(), text(kind)),
                                    ("message".into(), text("Test status collected")),
                                    ("reference".into(), Value::Optional(None)),
                                ]
                                .into(),
                            ),
                        ),
                    ]
                    .into(),
                )))
            })
        }
    }

    let temp = tempfile::tempdir()?;
    let archive = temp.path().join("synthetic.zip");
    let db = temp.path().join("replay.sqlite");
    write_archive(
        &archive,
        "id,name,position,role_for_leader,reports_to,email\r\np1,Test Person,Reviewer,Owner,Lead,y@example.invalid\r\n",
        &format!("id,task,owner,due,status,source\r\n{TASK_ROW}"),
        &format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{EVENT}END:VCALENDAR\r\n"),
        Some(&REPLAY_MAIL.replace("2031-", "2026-")),
    );
    let first =
        crate::triage::replay::run_regular_day(&archive, &db, Arc::new(Classify), 3).await?;
    assert_eq!(
        (first.letters_released, first.open_mail_authorities),
        (4, 0)
    );
    let resumed =
        crate::triage::replay::run_regular_day(&archive, &db, Arc::new(Classify), 3).await?;
    assert_eq!(resumed.letters_released, 0);

    let storage = UserStorage::new(&db, Arc::new(DemoClock::System))?;
    let memory = storage.open_memory()?;
    let sender = memory.reserve_entity(NAMESPACE, &identity("person", "p1"))?;
    assert!(memory.reader().slot_entity(&sender)?.is_some());
    assert!(uuid::Uuid::parse_str(&sender.0).is_ok());
    let conn = rusqlite::Connection::open(&db)?;
    let recorded_person: String = conn.query_row(
        "SELECT json_extract(receipt, '$.evidence.person.id')
         FROM demo_simulated_mail_effect WHERE disposition='status_collected'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(recorded_person, sender.0);
    let count = |sql: &str| -> Result<i64> { Ok(conn.query_row(sql, [], |r| r.get(0))?) };
    assert_eq!(
        count("SELECT count(*) FROM authored_activation WHERE action='enable'")?,
        4
    );
    assert_eq!(count("SELECT count(*) FROM authored_proposal")?, 0);
    assert_eq!(count("SELECT count(*) FROM authored_run_pin")?, 10);
    assert_eq!(count("SELECT count(*) FROM scheduler_schedules")?, 0);
    assert_eq!(
        count(
            "SELECT count(*) FROM authored_activation WHERE json_extract(document,'$.trigger.kind')='schedule'"
        )?,
        2
    );
    assert_eq!(
        count("SELECT count(*) FROM demo_simulated_mail_effect WHERE disposition='archived'")?,
        3
    );
    assert_eq!(
        count(
            "SELECT count(*) FROM demo_simulated_mail_effect WHERE disposition='status_collected'"
        )?,
        1
    );
    assert_eq!(
        count("SELECT count(*) FROM messages WHERE plugin='automation-effects'")?,
        4
    );
    assert_eq!(
        count("SELECT count(*) FROM chat_event WHERE pending > 0")?,
        0
    );
    Ok(())
}
