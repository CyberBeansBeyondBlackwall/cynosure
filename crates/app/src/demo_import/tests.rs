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

fn archive(path: &Path, labels: &str, subject: &str, owner: &str) {
    let mut zip = ZipWriter::new(File::create(path).unwrap());
    let tasks = format!(
        "id,task,owner,due,status,source\r\n{}",
        TASK_ROW.replace("Test Person", owner)
    );
    let org = format!("id,name,position,role_for_leader,reports_to\r\n{ORG_ROW}");
    let ics = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{EVENT}END:VCALENDAR\r\n");
    let inbox = format!(
        concat!(
            "id,category,received,from_name,expected_action,from_email,sender_role,to,subject,body,reason,extra\n",
            "m1,{}-cat,2031-01-02 11:12,Test Person,{}-act,tester@example.invalid,Owner,lead@example.invalid,{},\"line one\nline two\",{}-reason,{}-extra\n"
        ),
        labels, labels, subject, labels, labels
    );
    for (name, text) in [
        ("leader_profile.md", PROFILE),
        ("calendar.ics", &ics),
        ("org_structure.csv", &org),
        ("tasks.csv", &tasks),
        ("inbox.csv", &inbox),
    ] {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

async fn snapshot(storage: &UserStorage) -> (Vec<usize>, usize) {
    let memory = storage.open_memory().unwrap().reader();
    let lengths = ["demo:person:p1", "demo:task:t1", "demo:meeting:event-1"]
        .map(|id| memory.history(&EntityId(id.into()), 0, 100).unwrap().len());
    let mut channels = storage.open_channels().unwrap();
    mail::register(&mut channels).unwrap();
    let inbound = mail::reader(&channels, "test")
        .unwrap()
        .read_after(0, 100)
        .await
        .unwrap()
        .len();
    (lengths.into(), inbound)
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
            mail: 1
        }
    );
    assert!(!outcome.already_imported);
    assert_eq!(snapshot(&storage).await, (vec![2, 2, 1], 1));

    let memory = storage.open_memory().unwrap().reader();
    for (id, original) in [
        (PROFILE_SOURCE, PROFILE),
        ("demo:calendar.ics:event-1", EVENT),
        ("demo:org_structure.csv:p1", ORG_ROW),
        ("demo:tasks.csv:t1", TASK_ROW),
    ] {
        assert_eq!(memory.source(id).unwrap().unwrap(), original);
    }
    let task = EntityId("demo:task:t1".into());
    assert_eq!(memory.links(&task, 10).unwrap().len(), 1);
    let meeting = memory
        .history(&EntityId("demo:meeting:event-1".into()), 0, 10)
        .unwrap();
    let TrustedChange::Set { data, .. } = &meeting[0].kind else {
        panic!("expected meeting set");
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
    assert_eq!(snapshot(&storage).await, (vec![2, 2, 1], 1));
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
    let (source, change) = &plan.changes[0];
    memory.put_source(source, &plan.sources[source]).unwrap();
    memory.apply_trusted(source, change.clone()).unwrap();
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
