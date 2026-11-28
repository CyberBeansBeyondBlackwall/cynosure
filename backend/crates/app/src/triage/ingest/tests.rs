use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, Weak},
};

use cynosure_contract::{
    approval::ApprovalVerdict,
    channel::RunId,
    chat::DecisionRepeats,
    think::ThinkRequest,
    types::{Bindings, Value},
};
use cynosure_flow_executor::{ApprovalOutcome, Status};
use cynosure_llm_client::{
    MemoryTool, ModelStep, Step, StepFuture, ThinkError, ToolCall, ToolMode, ToolTurn,
};

use super::{as_record, as_text, text};
use crate::{DemoClock, Result, UserHost, UserStorage, mail};

const ORIGINAL: Letter = Letter {
    id: "original",
    sender: "rooms@example.test",
    body: "Can our team spend $120 to book the Cedar Room on Friday?",
    received: "2026-12-07T08:00:00Z",
};
const REPEAT: Letter = Letter {
    id: "repeat",
    sender: ORIGINAL.sender,
    body: "Please give the go-ahead for Friday's Cedar Room reservation at one hundred twenty dollars.",
    received: "2026-12-07T08:01:00Z",
};
const SAME_BODY: Letter = Letter {
    id: "same-body",
    received: "2026-12-07T08:02:00Z",
    ..ORIGINAL
};
const CHANGED: Letter = Letter {
    id: "changed",
    sender: ORIGINAL.sender,
    body: "Can our team spend $180 to book the Cedar Room on Friday?",
    received: "2026-12-07T08:03:00Z",
};
const OTHER_REQUESTER: Letter = Letter {
    id: "other-requester",
    sender: "events@example.test",
    ..SAME_BODY
};
const ORIGINAL_QUESTION: &str = "Approve $120 for the Cedar Room on Friday?";
const CHANGED_QUESTION: &str = "Approve $180 for the Cedar Room on Friday?";

#[derive(Clone, Copy)]
struct Letter {
    id: &'static str,
    sender: &'static str,
    body: &'static str,
    received: &'static str,
}

impl Letter {
    fn received_ms(self) -> i64 {
        chrono::DateTime::parse_from_rfc3339(self.received)
            .unwrap()
            .timestamp_millis()
    }

    fn source(self) -> String {
        format!("fixture/mail/{}", self.id)
    }

    async fn publish(self, host: &UserHost, storage: &UserStorage) -> Result<RunId> {
        let source = self.source();
        host.memory.put_source(&source, self.body)?;
        let mut fields: Bindings = [
            ("id", self.id),
            ("source", &source),
            ("subject", "Cedar Room booking"),
            ("body", self.body),
            ("from_email", self.sender),
            ("from_name", self.sender.split_once('@').unwrap().0),
            ("sender_role", "colleague"),
            ("to", "manager@example.test"),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), text(value)))
        .collect();
        fields.insert("received".into(), Value::Time(self.received.into()));
        let sequence = mail::register(&mut storage.open_channels()?)?
            .publish_event(mail::RECEIVED.into(), None, Value::Record(fields))
            .await?;
        Ok(RunId(format!("{}:{sequence}", host.mail_run_prefix)))
    }
}

#[derive(Clone)]
enum Reply {
    Decision(&'static str),
    DecisionWithOutcomeRepair(&'static str),
    DecisionWithoutLookup(&'static str),
    JoinObserved,
    JoinUnobserved(String),
    JoinAfterApproval,
}

struct Script {
    letters: Mutex<VecDeque<(Letter, Reply)>>,
    researched: Mutex<Vec<RunId>>,
    host: Mutex<Weak<UserHost>>,
}

impl Script {
    fn new(letters: impl IntoIterator<Item = (Letter, Reply)>) -> Arc<Self> {
        Arc::new(Self {
            letters: Mutex::new(letters.into_iter().collect()),
            researched: Mutex::default(),
            host: Mutex::default(),
        })
    }

    fn assert_researched(&self, runs: &[RunId]) {
        assert!(self.letters.lock().unwrap().is_empty());
        assert_eq!(self.researched.lock().unwrap().as_slice(), runs);
    }
}

impl ModelStep for Script {
    fn step<'a>(
        &'a self,
        request: &'a ThinkRequest,
        history: &'a [ToolTurn],
        mode: ToolMode,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            let (letter, reply) = self
                .letters
                .lock()
                .unwrap()
                .front()
                .cloned()
                .expect("redelivery must not rerun research");
            let event = as_record(&request.inputs["event"]);
            assert_eq!(as_text(&event["source"]), letter.source());
            assert_eq!(as_text(&event["body"]), letter.body);
            assert_eq!(as_text(&event["from_email"]), letter.sender);
            if history.is_empty() {
                assert_eq!(mode, ToolMode::Allow);
                self.researched
                    .lock()
                    .unwrap()
                    .push(request.invocation.run.clone());
                let mut calls = vec![ToolCall {
                    id: "source".into(),
                    tool: MemoryTool::ReadSource {
                        id: letter.source(),
                    },
                }];
                if !matches!(
                    reply,
                    Reply::JoinUnobserved(_) | Reply::DecisionWithoutLookup(_)
                ) {
                    calls.push(ToolCall {
                        id: "decisions".into(),
                        tool: MemoryTool::FindOpenMailDecisions {
                            query: "Cedar Room".into(),
                            cursor: None,
                            limit: 6,
                        },
                    });
                }
                return Ok(Step::Calls(calls));
            }
            assert_eq!(mode, ToolMode::FinalOnly);
            let [turn] = history else {
                panic!("expected one tool turn")
            };
            assert_eq!(turn[0].output["ok"], true);
            assert_eq!(turn[0].output["result"], letter.body);
            let candidates = if matches!(
                reply,
                Reply::JoinUnobserved(_) | Reply::DecisionWithoutLookup(_)
            ) {
                assert_eq!(turn.len(), 1);
                &[][..]
            } else {
                assert_eq!(turn.len(), 2);
                assert_eq!(turn[1].output["ok"], true);
                turn[1].output["result"]["decisions"]
                    .as_array()
                    .unwrap()
                    .as_slice()
            };
            if let [candidate] = candidates {
                assert_eq!(candidate["question"], ORIGINAL_QUESTION);
                assert_eq!(
                    candidate["prior_messages"][0]["source_id"],
                    ORIGINAL.source()
                );
                assert_eq!(
                    candidate["prior_messages"][0]["excerpt"],
                    format!("Cedar Room booking: {}", ORIGINAL.body)
                );
            }
            let repair_outcome = matches!(reply, Reply::DecisionWithOutcomeRepair(_));
            let (kind, message, reference) = match reply {
                Reply::Decision(question) | Reply::DecisionWithOutcomeRepair(question) => {
                    if letter.id == ORIGINAL.id {
                        assert!(candidates.is_empty());
                    } else {
                        assert_eq!(candidates.len(), 1);
                    }
                    ("decision", question, None)
                }
                Reply::DecisionWithoutLookup(question) => ("decision", question, None),
                Reply::JoinUnobserved(reference) => ("join", "Same terms", Some(reference)),
                Reply::JoinObserved | Reply::JoinAfterApproval => {
                    let [candidate] = candidates else {
                        panic!("expected the original authority")
                    };
                    let reference = candidate["authority_ref"].as_str().unwrap().to_owned();
                    if matches!(reply, Reply::JoinAfterApproval) {
                        // Settle the real authority after its successful read, before the join.
                        let host = self.host.lock().unwrap().upgrade().unwrap();
                        let decisions = host.list_mail_decisions(2).await.unwrap();
                        let [original] = decisions.as_slice() else {
                            panic!("expected one live authority")
                        };
                        assert_eq!(original.exact_ref.id(), reference);
                        assert_eq!(
                            host.approvals
                                .decide(&original.request, ApprovalVerdict::Approved)
                                .await
                                .unwrap(),
                            ApprovalOutcome::Applied
                        );
                    }
                    ("join", "Same room, date, and $120 price", Some(reference))
                }
            };
            let mut card = super::mail_card::fixture_card((kind == "decision").then_some(
                if message.contains("$180") {
                    "Согласовать бронь зала Cedar за $180?"
                } else {
                    "Согласовать бронь зала Cedar за $120?"
                },
            ));
            let correction = request.spec.task.contains("/card/yes_outcome");
            if repair_outcome {
                let Value::Optional(Some(card)) = &mut card else {
                    unreachable!("decision has a card")
                };
                let Value::Record(fields) = card.as_mut() else {
                    unreachable!("card is a record")
                };
                fields.insert(
                    "yes_outcome".into(),
                    text(if correction {
                        "Отмечу для проверки"
                    } else {
                        ""
                    }),
                );
                if correction {
                    fields.insert(
                        "yes_not_done".into(),
                        Value::Optional(Some(Box::new(text("Ещё не отметил бронь для проверки")))),
                    );
                }
            }
            if !repair_outcome || correction {
                self.letters.lock().unwrap().pop_front().unwrap();
            }
            Ok(Step::Final(Value::Record(
                [
                    ("summary".into(), text(letter.body)),
                    ("links".into(), Value::List(vec![])),
                    ("card".into(), card),
                    (
                        "intent".into(),
                        Value::Record(
                            [
                                ("kind".into(), text(kind)),
                                ("message".into(), text(message)),
                                (
                                    "reference".into(),
                                    Value::Optional(reference.map(|s| Box::new(text(&s)))),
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

fn storage() -> Result<(tempfile::TempDir, UserStorage)> {
    std::fs::create_dir_all("tmp")?;
    let dir = tempfile::tempdir_in("tmp")?;
    let clock = DemoClock::fixed_rfc3339("2026-12-07T09:00:00Z")?;
    let storage = UserStorage::new(dir.path().join("member.sqlite"), Arc::new(clock))?;
    Ok((dir, storage))
}

async fn deliver(host: &UserHost, storage: &UserStorage, letter: Letter) -> Result<RunId> {
    let run = letter.publish(host, storage).await?;
    host.drain_mail().await?;
    Ok(run)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn malformed_card_outcome_is_retried_before_the_card_is_published() -> Result<()> {
    let (_dir, storage) = storage()?;
    let model = Script::new([(
        ORIGINAL,
        Reply::DecisionWithOutcomeRepair(ORIGINAL_QUESTION),
    )]);
    let host = UserHost::open_ingestion(&storage, model.clone(), 2)?;
    let run = deliver(&host, &storage, ORIGINAL).await?;
    model.assert_researched(&[run]);
    let pages = host.chat.pending_pages()?;
    let [page] = pages.as_slice() else {
        panic!("expected one repaired card")
    };
    assert_eq!(
        page.card.yes_outcome.as_deref(),
        Some("Отмечу для проверки")
    );
    assert_eq!(page.card.no_outcome.as_deref(), Some("Отклонено"));
    assert_eq!(
        page.card.yes_not_done.as_deref(),
        Some("Ещё не отметил бронь для проверки")
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeats_join_one_frozen_card_and_changed_terms_open_another() -> Result<()> {
    let (_dir, storage) = storage()?;
    let model = Script::new([
        (ORIGINAL, Reply::Decision(ORIGINAL_QUESTION)),
        (REPEAT, Reply::JoinObserved),
        (SAME_BODY, Reply::JoinObserved),
        (CHANGED, Reply::Decision(CHANGED_QUESTION)),
    ]);
    let host = UserHost::open_ingestion(&storage, model.clone(), 2)?;
    let original_run = deliver(&host, &storage, ORIGINAL).await?;
    let first = host.chat.pending_pages()?.pop().expect("original card");
    assert_eq!(
        first.card.question,
        cynosure_contract::chat::plain("Согласовать бронь зала Cedar за $120?")
    );
    assert_eq!(first.card.extra, None);
    assert_eq!(first.requester_plural, Some(false));

    let paraphrase_run = deliver(&host, &storage, REPEAT).await?;
    let pages = host.chat.pending_pages()?;
    let [joined] = pages.as_slice() else {
        panic!("paraphrase must not make a card")
    };
    assert_eq!(joined.id, first.id);
    assert_eq!(joined.revision, first.revision);
    assert_eq!(joined.card, first.card);
    assert_eq!(
        joined.repeats,
        Some(DecisionRepeats {
            count: 1,
            latest_received_at: REPEAT.received_ms(),
            requester: Some("rooms".into()),
            since: Some(1796630400000),
        })
    );

    let identical_run = deliver(&host, &storage, SAME_BODY).await?;
    assert_ne!(identical_run, original_run);
    let redelivery_run = deliver(&host, &storage, REPEAT).await?;
    assert_ne!(redelivery_run, paraphrase_run);
    drop(host);

    let host = UserHost::open_ingestion(&storage, model.clone(), 2)?;
    host.drain_mail().await?;
    let second_redelivery = deliver(&host, &storage, SAME_BODY).await?;
    assert_ne!(second_redelivery, identical_run);
    let pages = host.chat.pending_pages()?;
    let [restored] = pages.as_slice() else {
        panic!("redelivery must not make a card")
    };
    assert_eq!(restored.id, first.id);
    assert_eq!(restored.revision, first.revision);
    assert_eq!(restored.card, first.card);
    assert_eq!(
        restored.repeats,
        Some(DecisionRepeats {
            count: 2,
            latest_received_at: SAME_BODY.received_ms(),
            requester: Some("rooms".into()),
            since: Some(1796630400000),
        })
    );

    let changed_run = deliver(&host, &storage, CHANGED).await?;
    model.assert_researched(&[
        original_run.clone(),
        paraphrase_run,
        identical_run,
        changed_run.clone(),
    ]);
    assert_eq!(host.chat.pending_pages()?.len(), 2);
    let decisions = host.list_mail_decisions(3).await?;
    assert_eq!(decisions.len(), 2);
    let original = decisions
        .iter()
        .find(|d| d.original.letter_source == ORIGINAL.source())
        .unwrap();
    let changed = decisions
        .iter()
        .find(|d| d.original.letter_source == CHANGED.source())
        .unwrap();
    assert_eq!(original.repeats, restored.repeats);
    assert_eq!(changed.exact_ref.invocation().run, changed_run);
    assert_eq!(changed.request.inputs["message"], text(CHANGED_QUESTION));
    assert_eq!(changed.repeats, None);

    assert_eq!(
        host.approvals
            .decide(&original.request, ApprovalVerdict::Approved)
            .await?,
        ApprovalOutcome::Applied
    );
    host.drain_mail().await?;
    assert!(matches!(
        host.status(&original_run).await?,
        Status::Completed { .. }
    ));
    let remaining = host.list_mail_decisions(3).await?;
    let [remaining] = remaining.as_slice() else {
        panic!("only changed terms should remain")
    };
    assert_eq!(remaining.exact_ref.id(), changed.exact_ref.id());
    let pages = host.chat.pending_pages()?;
    let [remaining_page] = pages.as_slice() else {
        panic!("approval must close the card and its repeats")
    };
    assert_ne!(remaining_page.id, first.id);
    assert_eq!(remaining_page.repeats, None);
    let history = host.chat.history(None, 32)?;
    let closed = history
        .messages
        .iter()
        .flat_map(|m| m.body.pages())
        .find(|p| p.id == first.id)
        .expect("closed decision retained");
    assert!(
        matches!(&closed.receipt, Some(cynosure_contract::chat::DecisionReceipt::Completed { action, .. }) if action.contains("без внешней отправки"))
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn identical_text_is_evidence_not_authority_to_join() -> Result<()> {
    use super::visibility::{RepeatVisibility, VisibilityOutcome::*};
    for (letter, reply, expected_question, observed, outcome) in [
        // Same request and scope. The script explicitly identifies the observed authority.
        (SAME_BODY, Reply::JoinObserved, None, 1, JoinedObservedRef),
        // Same delivery evidence, but the script proposes a different action instead.
        // This reproduces a split even with a successful lookup, not why a model split.
        (
            SAME_BODY,
            Reply::Decision("Approve paying the $120 deposit now?"),
            Some("Approve paying the $120 deposit now?"),
            1,
            SeparateApprovalPending,
        ),
        (
            SAME_BODY,
            Reply::DecisionWithoutLookup("Approve paying the $120 deposit now?"),
            Some("Approve paying the $120 deposit now?"),
            0,
            SeparateApprovalPending,
        ),
        // Same words, independent requester and budget. Not evidence of the same obligation.
        (
            OTHER_REQUESTER,
            Reply::Decision("Approve $120 against Events' budget?"),
            Some("Approve $120 against Events' budget?"),
            1,
            SeparateApprovalPending,
        ),
    ] {
        let (_dir, storage) = storage()?;
        let model = Script::new([
            (ORIGINAL, Reply::Decision(ORIGINAL_QUESTION)),
            (letter, reply),
        ]);
        let mut host = UserHost::open_ingestion(&storage, model.clone(), 2)?;
        assert!(super::visibility::read_report(&host).await?.is_none());
        Arc::get_mut(&mut host)
            .unwrap()
            .ingestion
            .as_mut()
            .unwrap()
            .visibility = Some(Mutex::default());
        let original_run = deliver(&host, &storage, ORIGINAL).await?;
        let original = host.list_mail_decisions(2).await?.pop().unwrap();
        let original_page = host.chat.pending_pages()?.pop().unwrap();

        assert_ne!(letter.source(), ORIGINAL.source());
        let later_run = deliver(&host, &storage, letter).await?;
        assert_ne!(later_run, original_run);
        model.assert_researched(&[original_run, later_run.clone()]);
        let decisions = host.list_mail_decisions(3).await?;
        let pages = host.chat.pending_pages()?;
        let retained = decisions
            .iter()
            .find(|d| d.exact_ref == original.exact_ref)
            .unwrap();
        assert_eq!(retained.request.inputs, original.request.inputs);
        let retained_page = pages.iter().find(|p| p.id == original_page.id).unwrap();
        assert_eq!(retained_page.card, original_page.card);
        assert_eq!(retained_page.revision, original_page.revision);

        let visibility = super::visibility::read_report(&host).await?.unwrap();
        assert_eq!(
            visibility,
            [
                RepeatVisibility {
                    prior_live_refs: 0,
                    lookup_refs: 0,
                    successful_lookup_pages: 1,
                    returned_prior_refs: 0,
                    outcome: SeparateApprovalPending
                },
                RepeatVisibility {
                    prior_live_refs: 1,
                    lookup_refs: 1,
                    successful_lookup_pages: observed,
                    returned_prior_refs: observed,
                    outcome
                },
            ]
        );
        assert_eq!(
            serde_json::to_value(&visibility[0])?,
            serde_json::json!({
                "prior_live_refs": 0, "lookup_refs": 0, "successful_lookup_pages": 1,
                "returned_prior_refs": 0, "outcome": "separate_approval_pending"
            })
        );

        if let Some(question) = expected_question {
            assert_eq!(decisions.len(), 2);
            assert_eq!(pages.len(), 2);
            let separate = decisions
                .iter()
                .find(|d| d.exact_ref.invocation().run == later_run)
                .unwrap();
            assert_eq!(separate.original.letter_source, letter.source());
            assert_eq!(separate.original.sender, letter.sender);
            assert_eq!(separate.request.inputs["message"], text(question));
            assert_eq!(separate.repeats, None);
            assert_eq!(retained.repeats, None);
            assert_eq!(retained_page.repeats, None);
        } else {
            assert_eq!(decisions.len(), 1);
            assert_eq!(pages.len(), 1);
            assert_eq!(
                retained.repeats,
                Some(DecisionRepeats {
                    count: 1,
                    latest_received_at: letter.received_ms(),
                    requester: Some("rooms".into()),
                    since: Some(1796630400000),
                })
            );
            assert_eq!(retained_page.repeats, retained.repeats);
            assert!(matches!(
                host.status(&later_run).await?,
                Status::Completed { .. }
            ));
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_real_authority_ref_is_rejected_if_this_letter_did_not_observe_it() -> Result<()> {
    let (_dir, storage) = storage()?;
    let model = Script::new([(ORIGINAL, Reply::Decision(ORIGINAL_QUESTION))]);
    let host = UserHost::open_ingestion(&storage, model.clone(), 2)?;
    let original_run = deliver(&host, &storage, ORIGINAL).await?;
    let original = host.list_mail_decisions(1).await?.pop().unwrap();
    model
        .letters
        .lock()
        .unwrap()
        .push_back((REPEAT, Reply::JoinUnobserved(original.exact_ref.id())));

    let rejected = REPEAT.publish(&host, &storage).await?;
    assert!(host.drain_mail().await.is_err());
    let Status::Failed { message } = host.status(&rejected).await? else {
        panic!("unobserved join must fail explicitly")
    };
    assert!(
        message.contains("invalid_or_unobserved_intent_reference"),
        "{message}"
    );
    model.assert_researched(&[original_run, rejected]);
    let decisions = host.list_mail_decisions(2).await?;
    let [live] = decisions.as_slice() else {
        panic!("original authority should be untouched")
    };
    assert_eq!(live.exact_ref.id(), original.exact_ref.id());
    assert_eq!(live.repeats, None);
    assert_eq!(host.chat.pending_pages()?.len(), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn selecting_an_authority_closed_after_the_tool_read_fails_without_a_new_card() -> Result<()>
{
    let (_dir, storage) = storage()?;
    let model = Script::new([
        (ORIGINAL, Reply::Decision(ORIGINAL_QUESTION)),
        (REPEAT, Reply::JoinAfterApproval),
    ]);
    let host = UserHost::open_ingestion(&storage, model.clone(), 2)?;
    *model.host.lock().unwrap() = Arc::downgrade(&host);
    let original_run = deliver(&host, &storage, ORIGINAL).await?;

    let rejected = REPEAT.publish(&host, &storage).await?;
    assert!(host.drain_mail().await.is_err());
    let Status::Failed { message } = host.status(&rejected).await? else {
        panic!("stale join must fail explicitly")
    };
    assert!(message.contains("stale or conflicts"), "{message}");
    model.assert_researched(&[original_run, rejected]);
    assert!(host.list_mail_decisions(2).await?.is_empty());
    crate::chat::sync(&host).await?;
    assert!(host.chat.pending_pages()?.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupted_research_restarts_without_misreporting_usage_or_multiplying_cards()
-> Result<()> {
    struct Paused(tokio::sync::Notify);
    impl ModelStep for Paused {
        fn step<'a>(
            &'a self,
            _: &'a ThinkRequest,
            _: &'a [ToolTurn],
            _: ToolMode,
        ) -> StepFuture<'a> {
            Box::pin(async move {
                self.0.notify_one();
                std::future::pending().await
            })
        }
    }

    let (_dir, storage) = storage()?;
    let paused = Arc::new(Paused(tokio::sync::Notify::new()));
    let host = UserHost::open_ingestion(&storage, paused.clone(), 2)?;
    let original_run = ORIGINAL.publish(&host, &storage).await?;
    let worker = tokio::spawn(async move { host.drain_mail().await });
    tokio::time::timeout(std::time::Duration::from_secs(5), paused.0.notified()).await?;
    worker.abort();
    assert!(worker.await.unwrap_err().is_cancelled());

    let model = Script::new([(ORIGINAL, Reply::Decision(ORIGINAL_QUESTION))]);
    let host = UserHost::open_ingestion(&storage, model.clone(), 2)?;
    host.drain_mail().await?;
    model.assert_researched(&[original_run]);
    assert_eq!(host.chat.pending_pages()?.len(), 1);
    let db = rusqlite::Connection::open(&storage.path)?;
    let mut stmt = db.prepare(
        "SELECT status, turns IS NULL FROM mail_ingestion_attempt_v1 WHERE source=?1 ORDER BY id",
    )?;
    let rows = stmt
        .query_map([ORIGINAL.source()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        rows,
        vec![("interrupted".into(), true), ("accepted".into(), false)]
    );
    Ok(())
}

#[derive(Clone, Copy)]
enum Fault {
    Schema,
    InvalidSummary,
    Unavailable,
    InvalidToolCall,
}

struct Faulted {
    script: Arc<Script>,
    faults: Mutex<VecDeque<Fault>>,
    final_turns: Mutex<Vec<(RunId, String)>>,
}

impl ModelStep for Faulted {
    fn step<'a>(
        &'a self,
        request: &'a ThinkRequest,
        history: &'a [ToolTurn],
        mode: ToolMode,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            if history.is_empty() {
                return self.script.step(request, history, mode).await;
            }
            let [turn] = history else {
                panic!("recovery must keep the original history")
            };
            assert_eq!(turn[0].output["ok"], true);
            assert_eq!(mode, ToolMode::FinalOnly);
            self.final_turns
                .lock()
                .unwrap()
                .push((request.invocation.run.clone(), request.spec.task.clone()));
            let fault = self.faults.lock().unwrap().pop_front();
            match fault {
                Some(Fault::Schema) => Err(ThinkError::SchemaMismatch),
                Some(Fault::Unavailable) => Err(ThinkError::HttpStatus(503)),
                Some(Fault::InvalidToolCall) => Err(ThinkError::InvalidToolCall),
                Some(Fault::InvalidSummary) => Ok(Step::Final(Value::Record(
                    [
                        ("summary".into(), text("")),
                        ("card".into(), Value::Optional(None)),
                        ("links".into(), Value::List(vec![])),
                        (
                            "intent".into(),
                            Value::Record(
                                [
                                    ("kind".into(), text("decision")),
                                    (
                                        "message".into(),
                                        text("invalid candidate should not become a card"),
                                    ),
                                    ("reference".into(), Value::Optional(None)),
                                ]
                                .into(),
                            ),
                        ),
                    ]
                    .into(),
                ))),
                None => self.script.step(request, history, mode).await,
            }
        })
    }
}

fn diagnostics(
    storage: &UserStorage,
    source: &str,
) -> Result<(String, u32, u32, serde_json::Value, serde_json::Value)> {
    let db = rusqlite::Connection::open(&storage.path)?;
    let (status, calls, reads, turns, issues): (String, u32, u32, String, String) = db.query_row(
        "SELECT a.status,d.tool_calls,d.successful_reads,a.turns,d.issues
         FROM mail_ingestion_attempt_v1 a JOIN mail_ingestion_diagnostics_v1 d ON a.id=d.attempt_id
         WHERE a.source=?1",
        [source],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    Ok((
        status,
        calls,
        reads,
        serde_json::from_str(&turns)?,
        serde_json::from_str(&issues)?,
    ))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recovery_keeps_letter_history_and_applies_once_before_the_next_letter() -> Result<()> {
    for (fault, stage, code, hint) in [
        (
            Fault::Schema,
            "final_schema",
            "schema_mismatch",
            "did not match",
        ),
        (
            Fault::InvalidSummary,
            "host_validation",
            "invalid_summary_or_intent_text",
            "nonempty summary",
        ),
    ] {
        let (_dir, storage) = storage()?;
        let script = Script::new([
            (ORIGINAL, Reply::Decision(ORIGINAL_QUESTION)),
            (REPEAT, Reply::JoinObserved),
        ]);
        let model = Arc::new(Faulted {
            script: script.clone(),
            faults: Mutex::new([Fault::Unavailable, fault].into()),
            final_turns: Mutex::default(),
        });
        let host = UserHost::open_ingestion(&storage, model.clone(), 2)?;
        let first = deliver(&host, &storage, ORIGINAL).await?;
        drop(host);
        let host = UserHost::open_ingestion(&storage, model.clone(), 2)?;
        host.drain_mail().await?;
        let next = deliver(&host, &storage, REPEAT).await?;
        script.assert_researched(&[first.clone(), next.clone()]);
        let (status, calls, reads, turns, issues) = diagnostics(&storage, &ORIGINAL.source())?;
        assert_eq!((status.as_str(), calls, reads), ("accepted", 2, 2));
        assert_eq!(
            issues,
            serde_json::json!([
                {"step":2,"stage":"model_turn","code":"http_status","http_status":503,"retried":true},
                {"step":3,"stage":stage,"code":code,"http_status":null,"retried":true},
            ])
        );
        assert_eq!(turns.as_array().unwrap().len(), 4);
        for (index, turn) in turns.as_array().unwrap().iter().enumerate() {
            assert_eq!(turn["step"], index + 1);
            assert!(turn["usage"].is_null());
        }
        let final_turns = model.final_turns.lock().unwrap().clone();
        assert_eq!(
            final_turns.iter().map(|t| &t.0).collect::<Vec<_>>(),
            [&first, &first, &first, &next]
        );
        assert_eq!(final_turns[0].1, final_turns[1].1);
        assert!(final_turns[2].1.contains(hint));
        assert!(!final_turns[3].1.contains(hint));
        // Reopening and redelivering the recovered letter must not research
        // it again or duplicate the decision or repeat attachment.
        drop(host);
        let host = UserHost::open_ingestion(&storage, model.clone(), 2)?;
        let redelivery = deliver(&host, &storage, ORIGINAL).await?;
        assert_ne!(redelivery, first);
        script.assert_researched(&[first, next]);
        assert_eq!(model.final_turns.lock().unwrap().len(), 4);
        assert_eq!(host.chat.pending_pages()?.len(), 1);
        let decisions = host.list_mail_decisions(2).await?;
        assert_eq!(decisions.len(), 1);
        assert_eq!(decisions[0].repeats.as_ref().unwrap().count, 1);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exhausted_or_nonretryable_research_stays_failed_after_reopen() -> Result<()> {
    for (faults, code, turns_expected) in [
        (
            vec![Fault::Unavailable, Fault::Unavailable],
            "http_status",
            3,
        ),
        (vec![Fault::Schema, Fault::Schema], "schema_mismatch", 3),
        (vec![Fault::InvalidToolCall], "invalid_tool_call", 2),
    ] {
        let (_dir, storage) = storage()?;
        let script = Script::new([(ORIGINAL, Reply::Decision(ORIGINAL_QUESTION))]);
        let model = Arc::new(Faulted {
            script,
            faults: Mutex::new(faults.into()),
            final_turns: Mutex::default(),
        });
        let host = UserHost::open_ingestion(&storage, model.clone(), 2)?;
        let run = ORIGINAL.publish(&host, &storage).await?;
        assert!(host.drain_mail().await.is_err());
        drop(host);
        let host = UserHost::open_ingestion(&storage, model.clone(), 2)?;
        assert!(host.drain_mail().await.is_err());
        let Status::Failed { message } = host.status(&run).await? else {
            panic!("expected terminal failure")
        };
        assert_eq!(message, format!("mail research failed [{code}]"));
        let (status, calls, reads, turns, issues) = diagnostics(&storage, &ORIGINAL.source())?;
        assert_eq!((status.as_str(), calls, reads), ("failed", 2, 2));
        assert_eq!(turns.as_array().unwrap().len(), turns_expected);
        assert_eq!(issues[turns_expected - 2]["retried"], false);
        assert_eq!(model.final_turns.lock().unwrap().len(), turns_expected - 1);
        assert!(host.list_mail_decisions(2).await?.is_empty());
        assert!(host.chat.pending_pages()?.is_empty());
        assert!(
            super::effects::mail_entity_for_source(&host.memory.reader(), &ORIGINAL.source())?
                .is_none()
        );
    }
    Ok(())
}
