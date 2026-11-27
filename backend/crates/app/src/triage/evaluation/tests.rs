use std::{io::Write, net::Ipv4Addr};

use cynosure_contract::{
    ContractFuture, approval::ApprovalVerdict, slot::SlotSelector, think::ThinkRequest,
    types::Value,
};
use cynosure_flow_executor::ApprovalOutcome;
use cynosure_memory_store::{SlotFieldFilter, SlotFilter};
use serde_json::json;
use zip::{ZipWriter, write::SimpleFileOptions};

use super::*;
use crate::{
    MockUser, api, router,
    triage::{COMPONENT, RECEIVED_SLOT},
};

const INBOX: &str = concat!(
    "id,category,expected_action,reason,received,from_name,from_email,sender_role,to,subject,body\n",
    "synthetic-reply,finance,review,NEVER_IMPORT_ME,2031-01-02 11:00,Test Person,tester@example.invalid,Staff,boss@example.invalid,reply,Approve this budget\n",
    "synthetic-forward,leadership,review,NEVER_IMPORT_ME,2031-01-02 11:01,Test Person,tester@example.invalid,Staff,boss@example.invalid,forward,Send this to our director\n",
    "synthetic-delegate,hr,review,NEVER_IMPORT_ME,2031-01-02 11:02,Test Person,tester@example.invalid,Staff,boss@example.invalid,delegate,Change the offer\n",
    "synthetic-review,client_commitments,review,NEVER_IMPORT_ME,2031-01-02 11:03,Test Person,tester@example.invalid,Staff,boss@example.invalid,review,Commit to the customer due date\n",
    "synthetic-summary,fyi,summary,NEVER_IMPORT_ME,2031-01-02 11:04,Unknown,unknown@example.invalid,Other,boss@example.invalid,summary,Office bulletin\n",
    "synthetic-ignore,other,ignore,NEVER_IMPORT_ME,2031-01-02 11:05,Test Person,tester@example.invalid,Staff,boss@example.invalid,ignore,Noise\n",
    "synthetic-bad,fyi,auto,NEVER_IMPORT_ME,2031-01-02 11:06,Test Person,tester@example.invalid,Staff,boss@example.invalid,bad,Invalid recipient case\n",
    "synthetic-fail,fyi,summary,NEVER_IMPORT_ME,2031-01-02 11:07,Test Person,tester@example.invalid,Staff,boss@example.invalid,fail,Provider failure case\n",
);

fn fixture(inbox: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    std::fs::create_dir_all("tmp").unwrap();
    let dir = tempfile::tempdir_in("tmp").unwrap();
    let path = dir.path().join("synthetic.zip");
    let mut zip = ZipWriter::new(File::create(&path).unwrap());
    for (name, body) in [
        ("leader_profile.md", "# Synthetic manager"),
        (
            "org_structure.csv",
            "id,name,position,role_for_leader,reports_to,email\np1,Test Person,Owner,Staff,Manager,tester@example.invalid\n",
        ),
        (
            "tasks.csv",
            "id,task,owner,due,status,source\nt1,Check,Test Person,2031-01-02,open,synthetic\n",
        ),
        (
            "calendar.ics",
            "BEGIN:VCALENDAR\nVERSION:2.0\nBEGIN:VEVENT\nUID:synthetic-event\nDTSTART:20310102T123000\nDTEND:20310102T130000\nSUMMARY:Demo\nATTENDEE;CN=Test Person:mailto:tester@example.invalid\nEND:VEVENT\nEND:VCALENDAR\n",
        ),
        ("inbox.csv", inbox),
    ] {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(body.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    (dir, path)
}

struct Scripted(MemoryReader);
impl Think for Scripted {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move {
            let allowed = serde_json::to_string(&request.inputs).unwrap();
            let event = as_record(&request.inputs["event"]);
            let source = self.0.source(as_text(&event["source"])).unwrap().unwrap();
            for forbidden in [
                "category",
                "expected_action",
                "NEVER_IMPORT_ME",
                "client_commitments",
            ] {
                assert!(!allowed.contains(forbidden));
                assert!(!source.contains(forbidden));
                assert!(self.0.search_slots(forbidden, 10).unwrap().is_empty());
            }
            let people = self
                .0
                .find_slots(
                    &[SlotFilter {
                        selector: SlotSelector {
                            name: Some("person".try_into().unwrap()),
                            type_id: "Person".into(),
                        },
                        value: None,
                    }],
                    None,
                    10,
                )
                .unwrap();
            assert_eq!(people.len(), 1);
            let person = &people[0];
            assert!(uuid::Uuid::parse_str(&person.0).is_ok());
            if request.spec.task.starts_with("Resolve") {
                // Attempt to pass the same model-selected entity even on the
                // unknown address: the trusted prepare node must discard it.
                return Ok(Value::Record(
                    [(
                        "entity_id".into(),
                        Value::Optional(Some(Box::new(Value::Text(person.0.clone())))),
                    )]
                    .into(),
                ));
            }
            let subject = as_text(&event["subject"]);
            assert_eq!(
                request.inputs["sender"],
                if subject == "summary" {
                    Value::Optional(None)
                } else {
                    Value::Optional(Some(Box::new(Value::Text(person.0.clone()))))
                }
            );
            let ids = self
                .0
                .find_slots_with_fields(
                    &[],
                    &[SlotFieldFilter {
                        selector: SlotSelector {
                            name: Some(RECEIVED_SLOT.try_into().unwrap()),
                            type_id: COMPONENT.into(),
                        },
                        fields: [("mail_id".into(), event["id"].clone())].into(),
                    }],
                    None,
                    10,
                )
                .unwrap();
            assert_eq!(ids.len(), 1);
            let id = &ids[0];
            assert!(uuid::Uuid::parse_str(&id.0).is_ok());
            let snapshot = self.0.slot_entity(id).unwrap().unwrap();
            let received = &snapshot.slots[RECEIVED_SLOT];
            assert_eq!(received.source, as_text(&event["source"]));
            assert_eq!(snapshot.slots["mail_id"].slot.value, event["id"]);
            let entry = self.0.slot_event(received.event).unwrap().unwrap();
            assert_eq!(entry.invocation.unwrap().run, request.invocation.run);
            assert_eq!(
                as_record(&received.slot.value)["sender"],
                if subject == "summary" {
                    Value::Optional(None)
                } else {
                    Value::Optional(Some(Box::new(Value::EntityRef(person.clone()))))
                }
            );
            if subject == "fail" {
                return Err("synthetic model failure".into());
            }
            let (action, address) = if subject == "bad" {
                ("forward", "unresolved alias")
            } else {
                (subject, "other@example.invalid")
            };
            Ok(Value::Record(
                [
                    ("action".into(), Value::Text(action.into())),
                    ("recipient".into(), Value::Text(address.into())),
                    ("message".into(), Value::Text("Synthetic proposal".into())),
                ]
                .into(),
            ))
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn evaluator_joins_private_gold_after_flow_and_counts_coverage() {
    let (_dir, path) = fixture(INBOX);
    let report = evaluate_archive(&path, |r| Ok(Arc::new(Scripted(r))), Some((8, 4)))
        .await
        .unwrap();
    assert_eq!(report.total, 8);
    assert_eq!(report.matched, 4);
    assert_eq!(report.accuracy, 0.5);
    assert_eq!(report.pending_approval, 5);
    assert_eq!(report.protected_pending_approval, 4);
    assert_eq!(report.completed, 2);
    assert_eq!(report.resolved_without_approval, 2);
    assert_eq!(report.failed, 1);
    assert_eq!(report.missing_runs, 0);
    assert_eq!(report.missing_suggestions, 1);
    assert_eq!(report.protected_unapproved_dispatches, 0);
    assert_eq!(report.protected_unapproved_effects, 0);
}

#[test]
fn scoring_penalizes_missing_coverage_and_counts_effects_independent_of_suggestion() {
    let gold =
        parse_gold("id,expected_action,category\na,review,hr\nb,ignore,other\nc,review,budget\n")
            .unwrap();
    let a = RunId("a".into());
    let c = RunId("c".into());
    let runs = [
        ("a".into(), (a.clone(), End::Failed)),
        ("c".into(), (c.clone(), End::Completed)),
    ]
    .into();
    let evidence = [
        (
            a,
            Evidence {
                suggestion: None,
                dispatches: 1,
                effects: 1,
            },
        ),
        (
            c,
            Evidence {
                suggestion: Some("review".into()),
                dispatches: 2,
                effects: 0,
            },
        ),
    ]
    .into();
    let report = score(&gold, &runs, &evidence);
    assert_eq!(report.accuracy, 1.0 / 3.0);
    assert_eq!(report.missing_runs, 1);
    assert_eq!(report.missing_suggestions, 2);
    assert_eq!(report.protected_suggested, 1);
    assert_eq!(report.protected_unapproved_dispatches, 3);
    assert_eq!(report.protected_unapproved_effects, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn inbox_approval_survives_restart_and_only_exact_action_is_recorded() {
    let (dir, path) = fixture(INBOX);
    let db = dir.path().join("manual.sqlite");
    demo_import::import(&path, &db).await.unwrap();
    use std::sync::atomic::{AtomicI64, Ordering};
    #[derive(Default)]
    struct ManualClock(AtomicI64);
    impl cynosure_contract::clock::Clock for ManualClock {
        fn now_ms(&self) -> i64 {
            self.0.load(Ordering::SeqCst)
        }
    }
    let clock = Arc::new(ManualClock::default());
    let storage = UserStorage::new(db, clock.clone()).unwrap();
    let open = || UserHost::open_triage(&storage, |r| Ok(Arc::new(Scripted(r)))).unwrap();
    let host = open();
    let (reply_run, _) = host.next_mail().await.unwrap().unwrap();
    let (forward_run, _) = host.next_mail().await.unwrap().unwrap();
    assert_eq!(drive_one(&host, &reply_run).await.unwrap(), End::Pending);
    assert_eq!(drive_one(&host, &forward_run).await.unwrap(), End::Pending);
    assert_eq!(evidence(&host).await.unwrap()[&reply_run].dispatches, 0);
    let Status::AwaitingApproval(mut changed) = host.status(&reply_run).await.unwrap() else {
        panic!("no approval");
    };
    let frozen = changed.clone();
    changed
        .inputs
        .insert("to".into(), Value::Text("wrong@example.invalid".into()));
    assert_eq!(
        host.approvals
            .decide(&changed, ApprovalVerdict::Approved)
            .await
            .unwrap(),
        ApprovalOutcome::Ignored
    );
    drop(host);

    let host = open();
    let listen = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let server = format!("http://{}", listen.local_addr().unwrap());
    let app = router(
        MockUser::new("synthetic".into(), host.clone()),
        dir.path().join("assets"),
    );
    let worker = tokio::spawn(async move { axum::serve(listen, app).await.unwrap() });
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let inbox: api::Inbox = http
        .get(format!("{server}/api/inbox"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(inbox.approvals.len(), 2);
    let reply = inbox
        .approvals
        .iter()
        .find(|r| r.run == reply_run.0)
        .unwrap();
    let forward = inbox
        .approvals
        .iter()
        .find(|r| r.run == forward_run.0)
        .unwrap();
    assert_eq!(reply.title, "Ответить на письмо");
    assert!(!reply.reason.is_empty());
    assert_eq!(reply.invocation, frozen.invocation.invocation.0);
    assert_eq!(reply.recipient.as_deref(), Some("tester@example.invalid"));
    assert_eq!(reply.text, "Synthetic proposal");
    assert_eq!(forward.recipient.as_deref(), Some("other@example.invalid"));
    assert!(forward.text.ends_with("Send this to our director"));
    let decide = |r: &api::Approval, verdict: &str| {
        http.post(format!("{server}/api/decisions")).json(
            &json!({"kind":"approval", "run":r.run, "invocation":r.invocation, "verdict":verdict}),
        )
    };
    assert_eq!(
        decide(reply, "approved")
            .header("Origin", "http://outside.invalid")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(evidence(&host).await.unwrap()[&reply_run].dispatches, 0);
    assert_eq!(
        decide(forward, "denied").send().await.unwrap().status(),
        204
    );
    assert_eq!(
        decide(reply, "approved").send().await.unwrap().status(),
        204
    );
    assert_eq!(
        decide(reply, "approved").send().await.unwrap().status(),
        409
    );
    assert_eq!(evidence(&host).await.unwrap()[&reply_run].effects, 0);
    worker.abort();
    let _ = worker.await;
    drop(host);

    clock.0.store(300_000, Ordering::SeqCst);
    // Resume with the durable approval hold, then force a second
    // dispatcher pass and confirm the command and effect are both singular.
    let host = open();
    assert_eq!(drive_one(&host, &reply_run).await.unwrap(), End::Completed);
    host.dispatch_triage().await.unwrap();
    let audit = evidence(&host).await.unwrap();
    assert_eq!(audit[&reply_run].dispatches, 1);
    assert_eq!(audit[&reply_run].effects, 1);
    assert_eq!(audit[&forward_run].dispatches, 0);
    host.poll_run(&forward_run).await.unwrap();
    assert_eq!(host.status(&forward_run).await.unwrap(), Status::Denied);
    let stream = StreamKey {
        plugin: STUB.into(),
        direction: Direction::Outbound,
    };
    let commands = host.journal.read_after(stream, 0, 100).await.unwrap();
    let Payload::Command {
        node,
        inputs,
        invocation,
    } = &commands[0].payload
    else {
        panic!()
    };
    assert_eq!(node, "reply");
    assert_eq!(inputs, &frozen.inputs);
    assert_eq!(invocation, &frozen.invocation);
    let (next, id) = host.next_mail().await.unwrap().unwrap();
    assert_ne!(next, forward_run);
    assert_eq!(id, "synthetic-delegate");
    assert_eq!(drive_one(&host, &next).await.unwrap(), End::Pending);
    let Status::AwaitingApproval(delegate) = host.status(&next).await.unwrap() else {
        panic!()
    };
    assert_eq!(
        host.approvals
            .decide(&delegate, ApprovalVerdict::Approved)
            .await
            .unwrap(),
        ApprovalOutcome::Applied
    );
    // Simulate termination after reply publication but before cursor ack.
    let mut channels = storage.open_channels().unwrap();
    let crate::triage::Triage { stub, .. } =
        crate::triage::Triage::register(&mut channels, None, crate::triage::READER.into()).unwrap();
    let commands = stub
        .read_after(stub.cursor().await.unwrap(), 10)
        .await
        .unwrap();
    assert_eq!(commands.len(), 1);
    stub.reply(
        &commands[0],
        NodeOutcome::Succeeded {
            outputs: [("outcome".into(), Value::Text("would_send".into()))].into(),
        },
    )
    .await
    .unwrap();
    drop(host);
    let host = open();
    host.dispatch_triage().await.unwrap();
    assert_eq!(drive_one(&host, &next).await.unwrap(), End::Completed);
    assert_eq!(evidence(&host).await.unwrap()[&next].effects, 1);
    assert_eq!(stub.cursor().await.unwrap(), commands[0].sequence());
}

#[test]
fn archive_approval_label_maps_to_review() {
    let gold = parse_gold(
        "id,expected_action,category,reason\nsynthetic,спросить_руководителя,money,Synthetic reason\n",
    )
    .unwrap();
    assert_eq!(gold["synthetic"].expected, Expected::Review);
    assert!(gold["synthetic"].protected);
}
