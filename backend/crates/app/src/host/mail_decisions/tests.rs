use std::sync::Arc;

use cynosure_contract::{approval::ApprovalVerdict, chat::*};
use cynosure_flow_executor::ApprovalOutcome;

use super::*;
use crate::{DemoClock, UserStorage, chat};

async fn publish_letter(host: &UserHost, storage: &UserStorage) -> Result<u64> {
    let endpoint = mail::register(&mut storage.open_channels()?)?;
    let mut fields: Bindings = [
        ("id", "one"),
        ("source", "fixture/letter/original"),
        ("subject", "Review the plan"),
        ("body", "Please review the current plan."),
        ("from_email", "sender@example.test"),
        ("from_name", "Sender"),
        ("sender_role", "colleague"),
        ("to", "recipient@example.test"),
    ]
    .into_iter()
    .map(|(k, v)| (k.into(), Value::Text(v.into())))
    .collect();
    fields.insert(
        "received".into(),
        Value::Time("2026-12-07T08:00:00Z".into()),
    );
    host.memory
        .put_source("fixture/letter/original", "Synthetic original")?;
    Ok(endpoint
        .publish_event(mail::RECEIVED.into(), None, Value::Record(fields))
        .await?)
}

async fn fixture(host: &UserHost, storage: &UserStorage) -> Result<RunId> {
    publish_letter(host, storage).await?;
    let (run, _) = host.next_mail().await?.expect("mail run");
    for _ in 0..40 {
        if matches!(host.status(&run).await?, Status::AwaitingApproval(_)) {
            return Ok(run);
        }
        host.poll_run(&run).await?;
        host.dispatch_triage().await?;
    }
    Err("mail did not reach an approval".into())
}

fn storage() -> Result<(tempfile::TempDir, UserStorage)> {
    std::fs::create_dir_all("tmp")?;
    let dir = tempfile::tempdir_in("tmp")?;
    let store = UserStorage::new(
        dir.path().join("member.sqlite"),
        Arc::new(DemoClock::System),
    )?;
    Ok((dir, store))
}

fn open(storage: &UserStorage) -> Result<Arc<UserHost>> {
    UserHost::open_triage(storage, |_| Ok(Arc::new(triage::OfflineThink)))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attach_survives_restart_and_follows_the_morning_without_reapproving() -> Result<()> {
    let (_dir, storage) = storage()?;
    let host = open(&storage)?;
    let run = fixture(&host, &storage).await?;
    assert!(host.chat.pending_pages()?.is_empty());
    let snapshot = host
        .list_mail_decisions(1)
        .await?
        .pop()
        .expect("unshown approval");
    assert_eq!(snapshot.exact_ref.invocation().run, run);
    assert_eq!(snapshot.original.subject, "Review the plan");
    assert!(snapshot.repeats.is_none());
    let exact = &snapshot.exact_ref;
    assert_eq!(
        host.attach_mail_repeat(&snapshot.original.letter_source, 99, exact)
            .await?,
        AttachMailRepeat::Original
    );
    assert_eq!(
        host.attach_mail_repeat("fixture/repeat/first", 250, exact)
            .await?,
        AttachMailRepeat::Attached
    );
    assert!(host.chat.pending_pages()?.is_empty());
    chat::sync(&host).await?;
    let original = host
        .chat
        .pending_pages()?
        .pop()
        .expect("published approval");
    assert_eq!(
        original.repeats,
        Some(DecisionRepeats {
            count: 1,
            latest_received_at: 250,
            requester: Some("Sender".into()),
            since: Some(1796630400000),
        })
    );
    let morning = host.chat.publish(
        "fixture/morning",
        500,
        ChatBody::Morning {
            date: "2026-12-07".into(),
            time_zone: "UTC".into(),
            pages: vec![],
            done: vec![],
            day_groups: vec![],
            day: vec![],
            summary: None,
        },
        None,
        &[],
    )?;
    drop(host);
    let host = open(&storage)?;
    let relisted = host
        .list_mail_decisions(64)
        .await?
        .pop()
        .expect("restored authority");
    assert_eq!(relisted.exact_ref.id(), exact.id());
    assert_eq!(
        host.attach_mail_repeat("fixture/repeat/first", 999, exact)
            .await?,
        AttachMailRepeat::AlreadyAttached
    );
    assert_eq!(
        host.attach_mail_repeat("fixture/repeat/older", 100, exact)
            .await?,
        AttachMailRepeat::Attached
    );
    let current = host
        .chat
        .get(ChatLink {
            message: morning.id,
            page: Some(original.id),
        })?
        .expect("current morning");
    let [page] = current.body.pages() else {
        panic!("expected one authority");
    };
    assert_eq!(
        page.repeats,
        Some(DecisionRepeats {
            count: 2,
            latest_received_at: 250,
            requester: Some("Sender".into()),
            since: Some(1796630400000),
        })
    );
    assert_eq!(page.id, original.id);
    assert_eq!(page.revision, original.revision);
    assert_eq!(page.card, original.card);
    let after = DateTime::from_timestamp_millis(100).unwrap();
    let through = DateTime::from_timestamp_millis(250).unwrap();
    assert_eq!(host.mail_awaiting_decision_count(after, through).await?, 1);
    let through_original = DateTime::from_timestamp_millis(1796630400000).unwrap();
    assert_eq!(
        host.mail_awaiting_decision_count(after, through_original)
            .await?,
        2
    );
    assert_eq!(
        host.approvals
            .decide(&snapshot.request, ApprovalVerdict::Denied)
            .await?,
        ApprovalOutcome::Applied
    );
    assert_eq!(
        host.chat
            .attach_mail_repeat("fixture/repeat/racer", 500, exact)?,
        AttachMailRepeat::Stale
    );
    assert_eq!(
        host.attach_mail_repeat("fixture/repeat/new", 500, exact)
            .await?,
        AttachMailRepeat::Stale
    );
    assert_eq!(
        host.attach_mail_repeat("fixture/repeat/first", 500, exact)
            .await?,
        AttachMailRepeat::AlreadyAttached
    );
    assert!(host.list_mail_decisions(64).await?.is_empty());
    assert_eq!(host.mail_awaiting_decision_count(after, through).await?, 0);
    chat::sync(&host).await?;
    assert!(host.chat.pending_pages()?.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grace_and_reopen_invalidate_the_previous_generation() -> Result<()> {
    let (_dir, storage) = storage()?;
    let host = open(&storage)?;
    fixture(&host, &storage).await?;
    let old = host.list_mail_decisions(1).await?.pop().unwrap();
    assert_eq!(
        host.approvals.grace(&old.request, 10, 20, true).await?,
        ApprovalOutcome::Applied
    );
    assert!(host.list_mail_decisions(1).await?.is_empty());
    assert_eq!(
        host.attach_mail_repeat("fixture/new", 100, &old.exact_ref)
            .await?,
        AttachMailRepeat::Stale
    );
    assert_eq!(
        host.approvals.revise(&old.request, 15, None).await?,
        ApprovalOutcome::Applied
    );
    let new = host.list_mail_decisions(1).await?.pop().unwrap();
    assert_ne!(old.exact_ref.id(), new.exact_ref.id());
    assert_eq!(
        host.attach_mail_repeat("fixture/new", 100, &old.exact_ref)
            .await?,
        AttachMailRepeat::Stale
    );
    assert_eq!(
        host.attach_mail_repeat("fixture/new", 100, &new.exact_ref)
            .await?,
        AttachMailRepeat::Attached
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn durable_web_reply_wins_before_the_executor_consumes_it() -> Result<()> {
    use cynosure_contract::{
        ContractFuture,
        flow::{ControlEdge, ControlRoute, DataEdge, Flow, Node, PortRef, Trigger},
        think::{Think, ThinkRequest, ThinkSpec},
    };
    use cynosure_flow_executor::Start;

    struct FixtureDraft;
    impl Think for FixtureDraft {
        fn think(&self, _: ThinkRequest) -> ContractFuture<'_, Value> {
            Box::pin(async {
                Ok(web_ask::draft_value(crate::api::MessageDraft {
                    recipient: "recipient@example.test".into(),
                    text: "Synthetic draft".into(),
                }))
            })
        }
    }
    let (_dir, storage) = storage()?;
    let host = UserHost::open_triage(&storage, |_| Ok(Arc::new(FixtureDraft)))?;
    let sequence = publish_letter(&host, &storage).await?;
    let run = RunId(format!("{}:{sequence}", host.mail_run_prefix));
    let flow = Flow {
        title: None,
        trigger: Trigger::PluginEvent {
            plugin: mail::PLUGIN.into(),
            event: mail::RECEIVED.into(),
        },
        entry: "draft".into(),
        nodes: [
            (
                "draft".into(),
                Node::Think {
                    spec: ThinkSpec {
                        effort: None,
                        task: "Synthetic draft".into(),
                        inputs: [("event".into(), mail::received_schema())].into(),
                        response: web_ask::draft_type(),
                    },
                },
            ),
            (
                "ask".into(),
                Node::Plugin {
                    node: web_ask::registration().key,
                    add_approval: false,
                    overrides: vec![],
                },
            ),
        ]
        .into(),
        control_edges: [(
            "ask".into(),
            ControlEdge {
                from: "draft".into(),
                to: "ask".into(),
                route: ControlRoute::Next,
            },
        )]
        .into(),
        data_edges: vec![DataEdge {
            from: PortRef {
                node: "draft".into(),
                port: "result".into(),
            },
            to: PortRef {
                node: "ask".into(),
                port: "draft".into(),
            },
            on: None,
        }],
        titles: Default::default(),
    };
    host.start(
        run.clone(),
        flow,
        Start::PluginEvent {
            reader: triage::READER.into(),
        },
    )
    .await?;
    host.poll_run(&run).await?;
    host.poll_run(&run).await?;
    let snapshot = host
        .list_mail_decisions(1)
        .await?
        .pop()
        .expect("unshown web ask");
    let Authority::Ask { sequence, .. } = snapshot.exact_ref.authority else {
        panic!("expected web ask authority");
    };
    assert!(web_ask::decide(host.clone(), sequence, crate::api::AskDecision::Reject).await?);
    assert!(matches!(
        host.status(&run).await?,
        Status::AwaitingReply { .. }
    ));
    // Use the checked snapshot directly at the commit boundary to reproduce
    // a reply that arrives after the optimistic liveness read.
    assert_eq!(
        host.chat
            .attach_mail_repeat("fixture/raced-web", 123, &snapshot.exact_ref)?,
        AttachMailRepeat::Stale
    );
    assert!(host.list_mail_decisions(1).await?.is_empty());
    Ok(())
}
