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
    let report = crate::triage::replay::run(&archive, &db, model.clone(), 3).await?;
    assert_eq!(report.letters_released, 4);
    assert!(!report.resumed);
    assert_eq!(&*model.0.lock().unwrap(), &["a", "b", "middle", "end"]);
    let report = crate::triage::replay::run(&archive, &db, model.clone(), 3).await?;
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
