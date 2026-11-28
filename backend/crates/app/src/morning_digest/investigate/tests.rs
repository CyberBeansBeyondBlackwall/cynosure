use std::sync::{
    Arc, Mutex,
    atomic::{AtomicI64, Ordering},
};

use cynosure_contract::{
    channel::{InvocationId, InvocationRef, RunId},
    clock::Clock,
    think::Think,
};
use cynosure_llm_client::{MemoryTool, ToolCall};
use serde_json::json;

use super::*;
use crate::morning_digest::compose::{self, Compose, ComposeState, Filling, StubModel};

struct TestClock(AtomicI64);
impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::Relaxed)
    }
}

struct Fixture {
    memory: Arc<MemoryStore>,
    state: Arc<ComposeState>,
    _dir: tempfile::TempDir,
    letters: BTreeMap<&'static str, String>,
    people: BTreeMap<&'static str, String>,
    onboarding: String,
}

fn fixture() -> Fixture {
    std::fs::create_dir_all("tmp").unwrap();
    let dir = tempfile::tempdir_in("tmp").unwrap();
    let path = dir.path().join("morning.sqlite");
    let clock = Arc::new(TestClock(AtomicI64::new(1_796_878_800_000)));
    let memory = crate::UserStorage::new(&path, clock.clone())
        .unwrap()
        .open_memory()
        .unwrap();
    let state = Arc::new(ComposeState::open(&path, clock).unwrap());
    memory.put_source("synthetic", "Synthetic morning").unwrap();
    let set = |entity: &EntityId, name: &str, type_id: &str, value: Value| {
        memory
            .apply_trusted_slot(
                "synthetic",
                SlotChange::Set {
                    entity: entity.clone(),
                    name: name.try_into().unwrap(),
                    slot: Slot {
                        type_id: type_id.into(),
                        value,
                    },
                },
            )
            .unwrap();
    };
    let record = |fields: &[(&str, &str)]| {
        Value::Record(
            fields
                .iter()
                .map(|(k, v)| ((*k).into(), Value::Text((*v).into())))
                .collect(),
        )
    };
    let mut letters = BTreeMap::new();
    for key in ["offer", "crm", "conference", "budget", "vacation"] {
        let id = memory.reserve_entity("synthetic-letter", key).unwrap();
        set(
            &id,
            "subject",
            "Text",
            Value::Text(format!("Письмо: {key}")),
        );
        letters.insert(key, id.0);
    }
    let mut people = BTreeMap::new();
    for (key, name) in [("oleg", "Олег Синтетов"), ("boris", "Борис Примеров")]
    {
        let id = memory.reserve_entity("synthetic-person", key).unwrap();
        set(
            &id,
            "person",
            "Person",
            record(&[
                ("name", name),
                ("position", "Синтетика"),
                ("reports_to", "fixture-lead"),
                ("role_for_leader", "подчинённый"),
            ]),
        );
        people.insert(key, id.0);
    }
    let task = memory
        .reserve_entity("synthetic-task", "onboarding")
        .unwrap();
    set(
        &task,
        "task",
        "Task",
        record(&[
            ("title", "Онбординг нового менеджера"),
            ("status", "в работе"),
        ]),
    );
    Fixture {
        memory,
        state,
        _dir: dir,
        letters,
        people,
        onboarding: task.0,
    }
}

fn candidates(f: &Fixture) -> Candidates {
    let decision = |id: &str, since: &str, repeats: usize| DecisionCandidate {
        id: id.into(),
        question: format!("Решение {id}?"),
        letter: Some(f.letters[id].clone()),
        requester: Some("Синтетический отправитель".into()),
        since: Some(since.into()),
        repeats: vec![f.letters[id].clone(); repeats],
        ..Default::default()
    };
    Candidates {
        date: "2026-12-10".into(),
        time_zone: "Europe/Moscow".into(),
        window: compose::Window {
            since: "2026-12-09T00:00:00+03:00".into(),
            until: "2026-12-10T08:00:00+03:00".into(),
            previous_morning: None,
        },
        // The collector's order: as the pages were published.
        decisions: vec![
            decision("crm", "2026-12-08T17:04:00+03:00", 2),
            decision("conference", "2026-12-07T09:11:00+03:00", 2),
            decision("vacation", "2026-12-07T11:48:00+03:00", 3),
            decision("budget", "2026-12-07T16:39:00+03:00", 4),
            decision("offer", "2026-12-07T15:24:00+03:00", 6),
        ],
        ..Default::default()
    }
}

fn outcome(text: &str, entity: &str) -> Outcome {
    Outcome {
        text: text.into(),
        entity: entity.into(),
    }
}

fn draft(f: &Fixture) -> Draft {
    let finding = |id: &str, outcomes: Vec<Outcome>, waits: &[&str]| Finding {
        id: id.into(),
        card: None,
        outcomes,
        waits_for: waits.iter().map(|w| (*w).into()).collect(),
        reason: format!("Факты о {id}"),
    };
    Draft {
        picture: "Оффер кандидату держит доступ к CRM и онбординг.".into(),
        decisions: vec![
            finding("conference", vec![], &[]),
            finding(
                "crm",
                vec![outcome("Отвечу Олегу", &f.people["oleg"])],
                &["offer"],
            ),
            finding("vacation", vec![], &[]),
            finding(
                "budget",
                vec![outcome(
                    "Борис запустит партнёрскую кампанию",
                    &f.people["boris"],
                )],
                &[],
            ),
            finding(
                "offer",
                vec![
                    outcome("Олег заведёт доступ к CRM", &f.people["oleg"]),
                    outcome("Анна начнёт онбординг", &f.onboarding),
                ],
                &[],
            ),
        ],
        include: vec![Reason {
            subject: "Оффер кандидату".into(),
            reason: "от него зависят два дела".into(),
        }],
        exclude: vec![Reason {
            subject: "Рассылка hh.ru".into(),
            reason: "рутина, в архив".into(),
        }],
    }
}

#[test]
fn decisions_order_by_readiness_then_what_they_move_then_the_wait() {
    let f = fixture();
    let ranks = order(&candidates(&f), &draft(&f));
    let ids: Vec<_> = ranks.iter().map(|r| r.id.as_str()).collect();
    // The offer moves two things; the budget one; conference and vacation
    // none, so the longer wait (Monday 09:11 before 11:48) goes first; access
    // to CRM waits for the offer and goes last however long it has waited.
    assert_eq!(ids, ["offer", "budget", "conference", "vacation", "crm"]);
    assert_eq!(ranks[0].moves, 2);
    assert!(ranks[0].ready);
    assert!(!ranks[4].ready);
    assert_eq!(ranks[4].moves, 1);
}

#[test]
fn a_draft_must_name_every_decision_and_only_openable_entities() {
    let f = fixture();
    let c = candidates(&f);
    let reader = f.memory.reader();
    assert_eq!(check(&c, &draft(&f), &reader), Ok(()));

    let mut missing = draft(&f);
    missing.decisions.pop();
    assert_eq!(check(&c, &missing, &reader), Err(Problem::Decisions));

    let mut twice = draft(&f);
    twice.decisions.push(twice.decisions[0].clone());
    assert_eq!(check(&c, &twice, &reader), Err(Problem::Decisions));

    let mut invented = draft(&f);
    invented.decisions[0].outcomes = vec![outcome("Кто-то что-то сделает", "no-such-id")];
    assert_eq!(check(&c, &invented, &reader), Err(Problem::UnknownEntity));

    // A letter has no profile to open from the sheet.
    let mut letter = draft(&f);
    letter.decisions[0].outcomes = vec![outcome("Отвечу", &f.letters["vacation"])];
    assert_eq!(check(&c, &letter, &reader), Err(Problem::UnknownEntity));

    let mut long = draft(&f);
    long.decisions[0].outcomes = vec![outcome(&"очень ".repeat(40), &f.people["oleg"])];
    assert_eq!(check(&c, &long, &reader), Err(Problem::Outcome));

    let mut cycle = draft(&f);
    cycle.decisions[4].waits_for = vec!["crm".into()];
    assert_eq!(check(&c, &cycle, &reader), Err(Problem::Waits));

    let mut own = draft(&f);
    own.decisions[0].waits_for = vec!["conference".into()];
    assert_eq!(check(&c, &own, &reader), Err(Problem::Waits));

    let mut unknown = draft(&f);
    unknown.decisions[0].waits_for = vec!["invented".into()];
    assert_eq!(check(&c, &unknown, &reader), Err(Problem::Waits));
}

/// A research model that reads one history, then answers with a draft.
struct Research {
    read: String,
    draft: Draft,
    results: Mutex<Vec<serde_json::Value>>,
}

impl ModelStep for Research {
    fn step<'a>(
        &'a self,
        request: &'a ThinkRequest,
        history: &'a [ToolTurn],
        mode: ToolMode,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            assert!(is_investigation(&request.spec));
            assert_eq!(request.spec.effort, Some(EFFORT));
            if let Some(turn) = history.first() {
                *self.results.lock().unwrap() = turn.iter().map(|r| r.output.clone()).collect();
                return Ok(Step::Final(self.draft.encode()));
            }
            assert_eq!(mode, ToolMode::Allow);
            Ok(Step::Calls(vec![ToolCall {
                id: "call-1".into(),
                tool: MemoryTool::History {
                    id: EntityId(self.read.clone()),
                    after: None,
                    limit: 10,
                },
            }]))
        })
    }
}

#[tokio::test]
async fn research_reads_memory_stores_the_draft_and_links_and_orders_the_summary() {
    let f = fixture();
    let research = Arc::new(Research {
        read: f.letters["offer"].clone(),
        draft: draft(&f),
        results: Default::default(),
    });
    let compose = Compose {
        inner: Arc::new(crate::NoModel),
        model: Arc::new(StubModel),
        research: research.clone(),
        memory: f.memory.clone(),
        state: f.state.clone(),
    };
    let run = RunId("morning-research".into());
    let request = ThinkRequest {
        assistant_name: None,
        invocation: InvocationRef {
            run: run.clone(),
            invocation: InvocationId("compose".into()),
        },
        spec: compose::spec(),
        inputs: [("candidates".into(), candidates(&f).encode())].into(),
    };
    let filling = Filling::decode(&compose.think(request.clone()).await.unwrap()).unwrap();
    assert_eq!(
        filling.decisions,
        ["offer", "budget", "conference", "vacation", "crm"]
    );

    // The history tool answered from memory.
    let results = research.results.lock().unwrap().clone();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["ok"], json!(true));
    assert_eq!(results[0]["result"][0]["operation"], json!("set"));
    assert_eq!(results[0]["result"][0]["source"], json!("synthetic"));

    // The draft is stored next to the summary and in memory.
    let stored = f.state.draft(&run).unwrap().expect("stored draft");
    assert_eq!(stored.draft, draft(&f));
    let reader = f.memory.reader();
    let entity = reader
        .slot_entity(&EntityId(stored.entity.clone()))
        .unwrap()
        .unwrap();
    let Value::Text(text) = &entity.slots[DRAFT_SLOT].slot.value else {
        panic!("draft text")
    };
    assert!(text.contains("Черновик утренней сводки 2026-12-10"));
    assert!(text.contains("прошлой сводки нет"));
    assert!(text.contains(
        "1. Решение offer?\n   готово; сдвинет 2; ждёт с 2026-12-07T15:24:00+03:00; повторов 6"
    ));
    assert!(text.contains("→ Олег заведёт доступ к CRM"));
    assert!(text.contains("ждёт другого решения: Решение offer?"));
    assert!(text.contains("НЕ В СВОДКУ\n- Рассылка hh.ru: рутина, в архив"));

    // Dependencies are links on the decision's letter, read back next morning.
    let links = reader
        .slot_links(&EntityId(f.letters["offer"].clone()), 20)
        .unwrap();
    let targets: Vec<_> = links
        .iter()
        .filter(|l| l.name.as_str().starts_with(MOVES))
        .map(|l| l.target.0.clone())
        .collect();
    assert_eq!(targets, [f.people["oleg"].clone(), f.onboarding.clone()]);
    let crm = reader
        .slot_links(&EntityId(f.letters["crm"].clone()), 20)
        .unwrap();
    assert!(
        crm.iter()
            .any(|l| l.name.as_str() == "decision.waits_for.1" && l.target.0 == f.letters["offer"])
    );
    let (outcomes, waits) = known(&reader, &EntityId(f.letters["offer"].clone())).unwrap();
    assert_eq!(outcomes, draft(&f).decisions[4].outcomes);
    assert!(waits.is_empty());

    let usage = f.state.usage(&run).unwrap();
    assert_eq!(usage.memory_reads, 1);
    // Two research turns and one compression.
    assert_eq!(usage.calls, 3);

    // A later morning that finds less removes what no longer holds.
    let mut later = draft(&f);
    later.decisions[4].outcomes.truncate(1);
    remember(&f.memory, "morning-2", &candidates(&f), &later, "later").unwrap();
    let (outcomes, _) = known(&reader, &EntityId(f.letters["offer"].clone())).unwrap();
    assert_eq!(outcomes, later.decisions[4].outcomes);
}

#[tokio::test]
async fn a_draft_that_cites_an_unknown_entity_goes_back_once_then_fails() {
    let f = fixture();
    let mut bad = draft(&f);
    bad.decisions[0].outcomes = vec![outcome("Кто-то что-то сделает", "no-such-id")];
    struct Always(Draft, Mutex<Vec<String>>);
    impl ModelStep for Always {
        fn step<'a>(
            &'a self,
            request: &'a ThinkRequest,
            _: &'a [ToolTurn],
            _: ToolMode,
        ) -> StepFuture<'a> {
            self.1.lock().unwrap().push(request.spec.task.clone());
            Box::pin(async move { Ok(Step::Final(self.0.encode())) })
        }
    }
    let research = Arc::new(Always(bad, Default::default()));
    let compose = Compose {
        inner: Arc::new(crate::NoModel),
        model: Arc::new(StubModel),
        research: research.clone(),
        memory: f.memory.clone(),
        state: f.state.clone(),
    };
    let run = RunId("morning-bad".into());
    let request = ThinkRequest {
        assistant_name: None,
        invocation: InvocationRef {
            run: run.clone(),
            invocation: InvocationId("compose".into()),
        },
        spec: compose::spec(),
        inputs: [("candidates".into(), candidates(&f).encode())].into(),
    };
    assert!(compose.think(request).await.is_err());
    let tasks = research.1.lock().unwrap().clone();
    assert_eq!(tasks.len(), 2);
    assert!(tasks[1].contains("not in memory"));
    // Nothing half-checked is stored or linked.
    assert!(f.state.draft(&run).unwrap().is_none());
    assert!(
        known(&f.memory.reader(), &EntityId(f.letters["offer"].clone()))
            .unwrap()
            .0
            .is_empty()
    );
}
