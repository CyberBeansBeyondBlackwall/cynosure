use super::*;
use crate::{DemoClock, NoModel};

#[tokio::test(flavor = "multi_thread")]
async fn trigger_creates_run() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let storage = UserStorage::new(dir.path().join("meeting.db"), Arc::new(DemoClock::System))?;
    let host = open(&storage, Arc::new(NoModel))?;
    let transcript = Transcript::parse("synthetic.txt", "00:00:03\nSynthetic sample\n")?;
    let (run, _) = meeting_ended(&host, &transcript).await?;
    host.meeting_protocol
        .as_ref()
        .unwrap()
        .start_next(&host)
        .await?;
    assert!(matches!(
        host.status(&run).await?,
        cynosure_flow_executor::Status::Ready { .. }
    ));
    Ok(())
}

use crate::api::AskDecision;
use cynosure_contract::slot::SlotChange;
use cynosure_contract::{ContractFuture, approval::ApprovalVerdict, think::ThinkRequest};
use cynosure_flow_executor::Status;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    None,
    Recover,
    Unresolvable,
    DropsItem,
}

struct Fake {
    fault: Fault,
    calls: Arc<std::sync::atomic::AtomicUsize>,
    timing: Option<&'static str>,
}
impl Think for Fake {
    fn think(&self, req: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move {
            self.calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            assert!(!req.inputs.contains_key("event"));
            assert!(!req.spec.inputs.contains_key("event"));
            let repair = req.inputs.contains_key("feedback");
            if repair {
                let feedback = as_text(&req.inputs["feedback"])?;
                assert!(feedback.contains("tasks[0].refs"));
                assert!(feedback.contains("tasks[0].condition"));
                assert!(!feedback.contains("after delivery"));
                assert!(req.inputs.contains_key("candidate"));
            }
            let broken =
                self.fault != Fault::None && (!repair || self.fault == Fault::Unresolvable);
            let revision = req.inputs.contains_key("previous");
            let transcript = as_text(&req.inputs["transcript"])?;
            assert!(transcript.contains("[S2] Prepare the brief"));
            assert!(!transcript.contains("meeting:"));
            if revision {
                assert_eq!(as_text(&req.inputs["comment"])?, "Shorten the task");
                assert_eq!(
                    model::decode(&req.inputs["previous"])?.tasks[0].refs,
                    ["S2"]
                );
            }
            let optional = |s: Option<&str>| Value::Optional(s.map(|s| Box::new(text(s))));
            Ok(model::record([
                ("decisions", Value::List(vec![])),
                ("questions", Value::List(vec![])),
                (
                    "tasks",
                    Value::List(if repair && self.fault == Fault::DropsItem {
                        vec![]
                    } else {
                        vec![model::record([
                            (
                                "statement",
                                text(if revision {
                                    "Prepare brief"
                                } else {
                                    "Prepare illustrated brief"
                                }),
                            ),
                            ("owner", optional(None)),
                            ("date", optional(None)),
                            ("timing", optional(self.timing)),
                            (
                                "condition",
                                optional(Some(if broken {
                                    "after delivery"
                                } else {
                                    "after the specs arrive"
                                })),
                            ),
                            (
                                "refs",
                                Value::List(vec![text(if broken { "2" } else { "S2" })]),
                            ),
                        ])]
                    }),
                ),
            ]))
        })
    }
}

async fn reach(
    host: &UserHost,
    run: &RunId,
    predicate: impl Fn(&Status) -> bool,
) -> Result<Status> {
    let installed = host.meeting_protocol.as_ref().unwrap();
    for _ in 0..80 {
        let status = host.status(run).await?;
        if predicate(&status) {
            return Ok(status);
        }
        assert!(!matches!(status, Status::Failed { .. }), "{status:?}");
        host.poll_run(run).await?;
        installed.dispatch(host).await?;
    }
    Err("expected state not reached".into())
}

const WORKING_DAYS: Option<&str> = Some("3–4 business days");

async fn setup(
    dir: &tempfile::TempDir,
    fault: Fault,
    timing: Option<&'static str>,
) -> Result<(Arc<UserHost>, RunId, Arc<std::sync::atomic::AtomicUsize>)> {
    let storage = UserStorage::new(dir.path().join("meeting.db"), Arc::new(DemoClock::System))?;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let host = open(
        &storage,
        Arc::new(Fake {
            fault,
            timing,
            calls: calls.clone(),
        }),
    )?;
    let transcript = Transcript::parse(
        "synthetic/july.txt",
        &format!(
            "00:00:03\nSynthetic lead-in\n00:00:10\nPrepare the brief {}after the specs arrive.\n",
            timing.map_or_else(String::new, |t| format!("in {t} ")),
        ),
    )?;
    let (run, _) = meeting_ended(&host, &transcript).await?;
    host.meeting_protocol
        .as_ref()
        .unwrap()
        .start_next(&host)
        .await?;
    Ok((host, run, calls))
}

fn asks(s: &Status) -> bool {
    matches!(s, Status::AwaitingReply {request} if request.node == web_ask::registration().key)
}

async fn assert_no_mail(host: &UserHost) -> Result<()> {
    let commands = host
        .meeting_protocol
        .as_ref()
        .unwrap()
        .commands
        .read_after(0, 128)
        .await?;
    assert!(
        !commands
            .iter()
            .any(|c| matches!(c.node(), "simulate_mail" | "record_tasks"))
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn july_like_conditional_deadline_revision_and_two_approvals() -> Result<()> {
    assert_deadline_through_revision_and_approval(
        WORKING_DAYS,
        "3–4 business days; условие: after the specs arrive",
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn condition_only_deadline_survives_revision_and_memory() -> Result<()> {
    assert_deadline_through_revision_and_approval(
        None,
        "условие: after the specs arrive (интервал и календарная дата не определены)",
    )
    .await
}

async fn assert_deadline_through_revision_and_approval(
    timing: Option<&'static str>,
    rendered: &str,
) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (host, run, calls) = setup(&dir, Fault::Recover, timing).await?;
    reach(&host, &run, asks).await?;
    let first = web_ask::pending(&host).await?.remove(0);
    assert!(first.draft.text.contains(rendered));
    assert!(first.draft.text.contains("ответственный: не определён"));
    assert!(first.draft.text.contains("july.txt#2 (00:00:10)"));
    assert_no_mail(&host).await?;
    crate::chat::sync(&host).await?;
    let card = host.chat.history(None, 1)?.messages.remove(0);
    let original = card.body.pages()[0].clone();
    let token = first.token.parse()?;
    use cynosure_contract::chat::{ChatLink, ChatSend};
    struct Revise;
    impl Think for Revise {
        fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
            Box::pin(async move {
                assert!(
                    matches!(&request.inputs["target"], Value::Text(text) if text.contains("draft_review"))
                );
                Ok(Value::Record(
                    [
                        ("kind".into(), Value::Text("revise".into())),
                        ("value".into(), Value::Text(String::new())),
                    ]
                    .into(),
                ))
            })
        }
    }
    let link = ChatLink {
        message: card.id,
        page: Some(original.id),
    };
    for text in ["Shorten the task", "Stale comment"] {
        host.chat
            .send(
                0,
                ChatSend {
                    scenario_revision: None,
                    text: text.into(),
                    reply_to: Some(link),
                },
            )?
            .unwrap();
    }
    assert!(crate::chat::step_replies(&host, &Revise).await?);
    host.poll_run(&run).await?;
    reach(&host, &run, asks).await?;
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 4);
    let second = web_ask::pending(&host).await?.remove(0);
    crate::chat::sync(&host).await?;
    assert!(crate::chat::step_replies(&host, &Revise).await?);
    assert!(!crate::chat::step_replies(&host, &Revise).await?);
    let revised: Vec<_> = host
        .chat
        .history(None, 4)?
        .messages
        .into_iter()
        .filter(|m| !m.body.pages().is_empty())
        .collect();
    assert_eq!(revised.len(), 1);
    assert_eq!(revised[0].id, card.id);
    let page = &revised[0].body.pages()[0];
    assert_eq!(page.id, original.id);
    assert!(page.revision > original.revision);
    assert_eq!(page.state, cynosure_contract::chat::DecisionState::Pending);
    assert_eq!(page.previous_drafts, vec![original.card.draft.unwrap()]);
    assert_eq!(page.card.draft.as_ref().unwrap().text, second.draft.text);
    assert_ne!(first.token, second.token);
    assert!(second.draft.text.contains("Prepare brief"));
    assert!(second.draft.text.contains(rendered));
    assert!(!web_ask::decide(host.clone(), token, AskDecision::Approve).await?);
    let protocol = pending_protocol(&host, &run).await?.unwrap();
    assert_eq!(protocol.tasks[0].date, None);
    assert_eq!(protocol.tasks[0].timing.as_deref(), timing);
    assert_eq!(protocol.tasks[0].owner, None);
    assert_eq!(
        protocol.tasks[0].condition.as_deref(),
        Some("after the specs arrive")
    );
    assert!(web_ask::decide(host.clone(), second.token.parse()?, AskDecision::Approve).await?);
    let Status::AwaitingApproval(request) =
        reach(&host, &run, |s| matches!(s, Status::AwaitingApproval(_))).await?
    else {
        unreachable!()
    };
    assert_no_mail(&host).await?;
    assert_eq!(request.node, mail_node());
    assert_eq!(request.inputs["message"], text(second.draft.text));
    host.approvals
        .decide(&request, ApprovalVerdict::Approved)
        .await?;
    let complete = reach(&host, &run, |s| matches!(s, Status::Completed { .. })).await?;
    assert_eq!(
        complete,
        Status::Completed {
            outputs: outcome("tasks_recorded")
        }
    );
    let db = rusqlite::Connection::open(dir.path().join("meeting.db"))?;
    let rows: Vec<(String, String)> = db
        .prepare("SELECT source, change FROM memory_event ORDER BY seq")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(rows.len(), 3);
    assert!(
        rows.iter()
            .all(|(source, _)| source.ends_with("july.txt#2"))
    );
    assert!(rows[1].1.contains("Prepare brief"));
    assert!(rows[2].1.contains("after the specs arrive") && rows[2].1.contains("july.txt#2"));
    let change: SlotChange = serde_json::from_str(&rows[2].1)?;
    let SlotChange::Set { slot, .. } = change else {
        panic!("expected an evidence slot write");
    };
    let details = as_record(&slot.value)?;
    assert_eq!(details["date"], Value::Optional(None));
    assert_eq!(
        details["timing"],
        Value::Optional(timing.map(|t| Box::new(text(t))))
    );
    assert_eq!(
        details["condition"],
        Value::Optional(Some(Box::new(text("after the specs arrive"))))
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn rejection_and_independent_denial_have_no_effects() -> Result<()> {
    for decision in [AskDecision::Reject, AskDecision::Approve] {
        let dir = tempfile::tempdir()?;
        let (host, run, _) = setup(&dir, Fault::None, WORKING_DAYS).await?;
        reach(&host, &run, asks).await?;
        let card = web_ask::pending(&host).await?.remove(0);
        let reject = matches!(decision, AskDecision::Reject);
        web_ask::decide(host.clone(), card.token.parse()?, decision).await?;
        if reject {
            assert_eq!(
                reach(&host, &run, |s| matches!(s, Status::Completed { .. })).await?,
                Status::Completed {
                    outputs: outcome("rejected")
                }
            );
        } else {
            let Status::AwaitingApproval(request) =
                reach(&host, &run, |s| matches!(s, Status::AwaitingApproval(_))).await?
            else {
                unreachable!()
            };
            host.approvals
                .decide(&request, ApprovalVerdict::Denied)
                .await?;
            assert_eq!(host.status(&run).await?, Status::Denied);
        }
        assert_no_mail(&host).await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn unrecoverable_or_deleted_item_never_reaches_review() -> Result<()> {
    for fault in [Fault::Unresolvable, Fault::DropsItem] {
        let dir = tempfile::tempdir()?;
        let (host, run, calls) = setup(&dir, fault, None).await?;
        reach(&host, &run, |s| matches!(s, Status::Failed { .. })).await?;
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 2);
        assert!(web_ask::pending(&host).await?.is_empty());
        assert_no_mail(&host).await?;
    }
    Ok(())
}

#[test]
fn archive_does_not_decode_or_import_summaries() -> Result<()> {
    use std::{fs::File, io::Write};
    use zip::write::SimpleFileOptions;
    let dir = tempfile::tempdir()?;
    let archive = dir.path().join("synthetic.zip");
    let file = File::create(&archive)?;
    let mut zip = zip::ZipWriter::new(file);
    for i in 1..=5 {
        zip.start_file(format!("folder/{i}.txt"), SimpleFileOptions::default())?;
        zip.write_all(b"00:00:00\nSynthetic segment one\n\n00:00:01\nSynthetic segment two\n")?;
        zip.start_file(
            format!("folder/{i}-Summary.txt"),
            SimpleFileOptions::default(),
        )?;
        zip.write_all(&[0xff, 0xff])?;
    }
    zip.finish()?;
    let transcripts = load_archive(&archive)?;
    assert_eq!(
        transcripts
            .iter()
            .map(Transcript::segment_count)
            .collect::<Vec<_>>(),
        vec![2; 5]
    );
    Ok(())
}

#[test]
fn rejects_conflicting_or_unsupported_deadline_fields() -> Result<()> {
    let sources = [(
        "1".into(),
        SegmentEvidence {
            source: "synthetic.txt#1",
            time: "00:00:01",
            text: "File the agenda by 2028-02-29. Prepare brief after the specs arrive.",
        },
    )]
    .into();
    let protocol = |date: Option<&str>, timing: Option<&str>, condition: Option<&str>| Protocol {
        decisions: vec![],
        questions: vec![],
        tasks: vec![Task {
            statement: if date.is_some() {
                "File the agenda"
            } else {
                "Prepare brief"
            }
            .into(),
            refs: vec!["1".into()],
            owner: None,
            date: date.map(str::to_owned),
            timing: timing.map(str::to_owned),
            condition: condition.map(str::to_owned),
        }],
    };
    protocol(None, None, Some("after the specs arrive")).validate(&sources)?;
    protocol(None, None, Some("After the specs\narrive")).validate(&sources)?;
    protocol(Some("2028-02-29"), None, None).validate(&sources)?;
    for invalid in [
        protocol(Some("2028-02-29"), Some("Friday"), None),
        protocol(Some("2028-02-29"), None, Some("after the specs arrive")),
        protocol(Some("2028-02-30"), None, None),
        protocol(Some("2028-03-01"), None, None),
        protocol(None, None, Some("after approval")),
        protocol(None, Some("3 weeks"), Some("after the specs arrive")),
        protocol(None, Some("by 2028-02-29"), Some("after approval")),
        protocol(None, None, Some("after the specs arriv")),
        protocol(None, None, Some(" ")),
        protocol(None, Some(" "), Some("after the specs arrive")),
    ] {
        assert!(invalid.validate(&sources).is_err());
    }
    Ok(())
}

pub(super) const PACKAGE: &str = include_str!("../../tests/fixtures/meeting.json");

#[test]
fn package_rejects_invalid_segments() -> Result<()> {
    let body: serde_json::Value = serde_json::from_str(PACKAGE)?;
    for (field, expected) in [
        (
            serde_json::json!([{"start": -0.1, "end": 2, "text": "A"}]),
            "segment 1",
        ),
        (
            serde_json::json!([{"start": 2, "end": 1, "text": "A"}]),
            "segment 1",
        ),
        (
            serde_json::json!([{"start": 1, "end": 2, "text": " "}]),
            "segment 1",
        ),
        (
            serde_json::json!([{"start": "1", "end": 2, "text": "A"}]),
            "invalid meeting package JSON",
        ),
    ] {
        let mut changed = body.clone();
        changed["segments"] = field;
        assert!(error(&changed.to_string()).contains(expected));
    }
    assert!(error(&PACKAGE.replace("09:30:00Z", "09:30:00")).contains("time offset"));
    assert!(error(&PACKAGE.replace("09:30:00Z", "11:30:00Z")).contains("end must follow"));
    assert!(error(&PACKAGE.replace("synthetic-observatory", "../escape")).contains("meeting_id"));
    assert!(error(&PACKAGE.replace("complete", "unknown")).contains("invalid meeting package"));
    assert!(error("").contains("invalid meeting package"));
    Ok(())
}

fn error(body: &str) -> String {
    MeetingPackage::parse(body).unwrap_err().to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn package_import_stages_each_source_and_publishes_complete_once() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let storage = UserStorage::new(dir.path().join("meeting.db"), Arc::new(DemoClock::System))?;
    let host = open(&storage, Arc::new(NoModel))?;
    let partial = MeetingPackage::parse(&PACKAGE.replace("complete", "partial"))?;
    assert!(
        ingest_package(&host, partial)
            .await
            .unwrap_err()
            .to_string()
            .contains("partial")
    );
    let package = MeetingPackage::parse(PACKAGE)?;
    let transcript = package.transcript()?;
    assert_eq!(transcript.segment_count(), 3);
    let (a, b) = tokio::try_join!(
        ingest_package(&host, package.clone()),
        ingest_package(&host, package.clone()),
    )?;
    assert_eq!(a, b);
    for (i, time) in ["00:00:00", "00:00:10", "00:00:23"].into_iter().enumerate() {
        let source = transcript.source_id(i);
        let body = host.memory.reader().source(&source)?.unwrap();
        assert!(body.starts_with(time));
        assert!(body.ends_with("https://telemost.yandex.ru/j/1000000000"));
    }
    let changed = MeetingPackage::parse(&PACKAGE.replace("телескоп", "объектив"))?;
    assert!(
        ingest_package(&host, changed)
            .await
            .unwrap_err()
            .to_string()
            .contains("different complete package")
    );

    drop(host);
    let host = open(&storage, Arc::new(NoModel))?;
    assert_eq!(ingest_package(&host, package).await?, a);
    let events = host
        .journal
        .read_after(
            StreamKey {
                plugin: TRIGGER.into(),
                direction: Direction::Inbound,
            },
            0,
            10,
        )
        .await?;
    assert_eq!(events.len(), 1);
    assert!(
        matches!(&events[0].payload, Payload::Event { event, run: None, .. } if event == ENDED)
    );
    Ok(())
}

#[test]
fn scheduled_time_zone_uses_the_offset_at_each_endpoint() -> Result<()> {
    let body = PACKAGE
        .replace("2026-12-10T09:30:00Z", "2026-11-01T05:30:00Z")
        .replace("2026-12-10T10:00:00Z", "2026-11-01T06:30:00Z");
    let mut package = MeetingPackage::parse(&body)?;
    package.in_zone(chrono_tz::America::New_York);
    assert_eq!(
        package.meeting.start.to_rfc3339(),
        "2026-11-01T01:30:00-04:00"
    );
    assert_eq!(
        package.meeting.end.to_rfc3339(),
        "2026-11-01T01:30:00-05:00"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_meeting_packages_complete_without_drafting_a_protocol() -> Result<()> {
    use cynosure_contract::chat::{ChatBody, TextPart};

    let dir = tempfile::tempdir()?;
    let storage = UserStorage::new(dir.path().join("meeting.db"), Arc::new(DemoClock::System))?;
    let host = open(&storage, Arc::new(NoModel))?;
    for explicit in [false, true] {
        let mut body: serde_json::Value = serde_json::from_str(PACKAGE)?;
        if explicit {
            body["meeting_id"] = serde_json::json!("synthetic-explicit-silence");
            body["no_speech"] = serde_json::json!(true);
            body.as_object_mut().unwrap().remove("segments");
        } else {
            body["segments"] = serde_json::json!([]);
        }
        let run = ingest_package(&host, MeetingPackage::parse(&body.to_string())?).await?;
        for _ in 0..12 {
            host.drive_once().await;
            if matches!(host.status(&run).await?, Status::Completed { .. }) {
                break;
            }
        }
        assert!(matches!(host.status(&run).await?, Status::Completed { .. }));
    }
    let notice_count = host
        .chat
        .history(None, 10)?
        .messages
        .into_iter()
        .filter(|message| {
            matches!(&message.body, ChatBody::Assistant { text } if
            matches!(text.as_slice(), [TextPart::Text { text }] if text == chat_gist::NO_SPEECH))
        })
        .count();
    assert_eq!(notice_count, 2);
    Ok(())
}
