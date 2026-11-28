use std::sync::{
    Arc, Mutex,
    atomic::{AtomicI64, Ordering},
};

use cynosure_contract::{
    channel::{InvocationId, InvocationRef},
    widget::WidgetCode,
};

use super::*;

struct TestClock(AtomicI64);
impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::Relaxed)
    }
}

pub(crate) fn candidates() -> Candidates {
    let task = |id: &str, kind, text: &str| TaskCandidate {
        id: id.into(),
        kind,
        text: text.into(),
        why: "Synthetic reason".into(),
        carried: None,
    };
    Candidates {
        date: "2026-12-10".into(),
        time_zone: "Europe/Moscow".into(),
        task_limit: 2,
        decisions: vec![
            DecisionCandidate {
                id: "page-a".into(),
                question: "Отправить ответ Иванову?".into(),
                ..Default::default()
            },
            DecisionCandidate {
                id: "page-b".into(),
                question: "Перенести встречу?".into(),
                ..Default::default()
            },
        ],
        tasks: vec![
            task("mail-1", TaskKind::Mail, "Пётр Иванов · Бюджет"),
            task("mail-2", TaskKind::Mail, "Вера Образцова · Отпуск"),
            task("mail-3", TaskKind::Mail, "Глеб Макетов · Доступы"),
            task("act-1", TaskKind::Action, "Подписать заявку на ноутбук"),
            task("act-2", TaskKind::Action, "Подготовить вопросы к бюджету"),
            task("act-3", TaskKind::Action, "Прочитать черновик регламента"),
        ],
        receipts: vec![
            ReceiptCandidate {
                id: "r-1".into(),
                person: "Пётр Иванов".into(),
                topic: "Перенос встречи".into(),
                action: "Ответил Иванову про перенос".into(),
            },
            ReceiptCandidate {
                id: "r-2".into(),
                person: "Вера Образцова".into(),
                topic: "Статус проекта".into(),
                action: "Переслал статус в архив".into(),
            },
        ],
        meetings: (0..3)
            .map(|i| MeetingCandidate {
                index: i,
                title: ["Планёрка", "Разбор кампании", "Синк с поддержкой"][i as usize].into(),
                start: format!("2026-12-10T1{i}:00:00+03:00"),
                end: format!("2026-12-10T1{i}:30:00+03:00"),
            })
            .collect(),
        ..Default::default()
    }
}

pub(crate) fn good() -> Filling {
    Filling {
        decisions: vec!["page-b".into(), "page-a".into()],
        tasks: ["mail-1", "mail-2", "mail-3", "act-2", "act-1"]
            .map(|id| TaskPick {
                id: id.into(),
                note: None,
            })
            .into(),
        mail: vec!["r-1".into()],
        folded: vec!["r-2".into()],
        groups: vec![
            "нужны вы".into(),
            "можно поручить".into(),
            "по желанию".into(),
        ],
        meetings: (0..3)
            .map(|i| MeetingPick {
                index: i,
                group: i,
                note: None,
            })
            .collect(),
    }
}

fn codes(filling: &Filling) -> Vec<(WidgetCode, String)> {
    check(&candidates(), filling)
        .into_iter()
        .map(|d| (d.code, d.pointer))
        .collect()
}

#[test]
fn a_complete_filling_passes_and_survives_the_wire() {
    assert_eq!(codes(&good()), vec![]);
    assert_eq!(Filling::decode(&good().encode()).unwrap(), good());
    let stub = StubModel::fill(&candidates());
    assert_eq!(check(&candidates(), &stub), vec![]);
}

#[test]
fn the_task_limit_counts_only_action_tasks() {
    // Three mail tasks and two actions fit a limit of two.
    assert!(codes(&good()).is_empty());
    let mut over = good();
    over.tasks.push(TaskPick {
        id: "act-3".into(),
        note: None,
    });
    assert_eq!(
        codes(&over),
        vec![(WidgetCode::TaskLimit, "/tasks/5/id".into())]
    );
}

#[test]
fn every_row_references_a_candidate_once() {
    let mut bad = good();
    bad.decisions = vec!["page-a".into(), "page-a".into(), "invented".into()];
    bad.tasks[0].id = "invented-task".into();
    bad.mail = vec!["r-1".into(), "r-x".into()];
    bad.folded = vec!["r-1".into()];
    let found = codes(&bad);
    for expected in [
        (WidgetCode::DuplicateRecord, "/decisions/1"),
        (WidgetCode::UnknownRecord, "/decisions/2"),
        (WidgetCode::MissingRecord, "/decisions"),
        (WidgetCode::UnknownRecord, "/tasks/0/id"),
        (WidgetCode::UnknownRecord, "/mail/1"),
        (WidgetCode::DuplicateRecord, "/folded/0"),
        (WidgetCode::MissingRecord, "/mail"),
    ] {
        assert!(
            found.contains(&(expected.0, expected.1.into())),
            "{expected:?} not in {found:?}"
        );
    }
}

#[test]
fn the_day_is_grouped_with_a_legend_in_filling_pointers() {
    let mut bad = good();
    bad.groups = vec![
        "нужны вы".into(),
        " ".into(),
        "a".into(),
        "b".into(),
        "c".into(),
    ];
    bad.meetings[1].group = 7;
    bad.meetings.pop();
    let found = codes(&bad);
    for expected in [
        (WidgetCode::TooManyGroups, "/groups"),
        (WidgetCode::GroupLabel, "/groups/1"),
        (WidgetCode::GroupAssignment, "/meetings/1/group"),
        (WidgetCode::GroupAssignment, "/meetings"),
    ] {
        assert!(
            found.contains(&(expected.0, expected.1.into())),
            "{expected:?} not in {found:?}"
        );
    }
    let mut ungrouped = good();
    ungrouped.groups.clear();
    ungrouped.meetings.clear();
    assert!(
        codes(&ungrouped)
            .iter()
            .filter(|(code, _)| *code == WidgetCode::GroupAssignment)
            .count()
            == 3
    );
}

#[test]
fn notes_add_a_fact_on_one_line() {
    let mut bad = good();
    bad.tasks[4].note = Some("Подписать заявку на ноутбук".into());
    bad.meetings[0].note = Some("Прогноза не будет.\nСпросите заранее".into());
    bad.tasks[3].note = Some("**Важно**: прогноза к встрече не будет".into());
    let found = codes(&bad);
    assert!(found.contains(&(WidgetCode::RepeatedCaption, "/tasks/4/note".into())));
    assert!(found.contains(&(WidgetCode::MultilineCaption, "/meetings/0/note".into())));
    assert!(found.contains(&(WidgetCode::Markup, "/tasks/3/note".into())));
    let mut fine = good();
    fine.tasks[4].note = Some("Без неё выход новичка сдвинется".into());
    assert!(codes(&fine).is_empty());
}

/// Replies in order; records the tasks it was sent.
pub(crate) struct Scripted {
    pub replies: Mutex<Vec<std::result::Result<Filling, &'static str>>>,
    pub tasks: Mutex<Vec<String>>,
}

impl Scripted {
    pub fn new(replies: Vec<std::result::Result<Filling, &'static str>>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies),
            tasks: Default::default(),
        })
    }
}

impl Think for Scripted {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move { Ok(self.think_metered(request).await?.value) })
    }
    fn think_metered(&self, request: ThinkRequest) -> ContractFuture<'_, Metered> {
        Box::pin(async move {
            assert_eq!(request.spec.effort, Some(EFFORT));
            self.tasks.lock().unwrap().push(request.spec.task.clone());
            let mut replies = self.replies.lock().unwrap();
            let reply = if replies.is_empty() {
                Err("script exhausted")
            } else {
                replies.remove(0)
            };
            Ok(Metered {
                value: reply?.encode(),
                usage: Some(ThinkUsage {
                    input_tokens: 1000,
                    output_tokens: 200,
                    reasoning_tokens: Some(50),
                }),
            })
        })
    }
}

fn request(run: &str) -> ThinkRequest {
    ThinkRequest {
        assistant_name: None,
        invocation: InvocationRef {
            run: RunId(run.into()),
            invocation: InvocationId("compose-1".into()),
        },
        spec: spec(),
        inputs: [("candidates".into(), candidates().encode())].into(),
    }
}

fn wrapper(
    model: Arc<Scripted>,
) -> (
    Compose,
    Arc<ComposeState>,
    Arc<TestClock>,
    tempfile::TempDir,
) {
    std::fs::create_dir_all("tmp").unwrap();
    let dir = tempfile::tempdir_in("tmp").unwrap();
    let clock = Arc::new(TestClock(AtomicI64::new(1_000)));
    let state =
        Arc::new(ComposeState::open(&dir.path().join("usage.sqlite"), clock.clone()).unwrap());
    let memory = crate::UserStorage::new(dir.path().join("usage.sqlite"), clock.clone())
        .unwrap()
        .open_memory()
        .unwrap();
    let compose = Compose {
        inner: Arc::new(crate::NoModel),
        model,
        research: Arc::new(super::super::investigate::ThinkStep(Arc::new(StubModel))),
        memory,
        state: state.clone(),
    };
    (compose, state, clock, dir)
}

#[tokio::test]
async fn diagnostics_go_back_to_the_model_with_their_place() {
    let mut bad = good();
    bad.folded.pop();
    let model = Scripted::new(vec![Ok(bad), Ok(good())]);
    let (compose, state, _, _dir) = wrapper(model.clone());
    let value = compose.think(request("morning-1")).await.unwrap();
    // Nothing moves and nothing waits: the collector's order stands.
    assert_eq!(
        Filling::decode(&value).unwrap(),
        Filling {
            decisions: vec!["page-a".into(), "page-b".into()],
            ..good()
        }
    );
    let tasks = model.tasks.lock().unwrap().clone();
    assert_eq!(tasks.len(), 2);
    assert!(!tasks[0].contains("Diagnostics"));
    assert!(tasks[1].contains("/mail: A receipt is neither an own row nor folded."));
    assert!(tasks[1].contains("\"folded\":[]"));
    let usage = state.usage(&RunId("morning-1".into())).unwrap();
    assert_eq!(
        usage,
        MorningUsage {
            // One tool-less research turn without usage, two compressions.
            calls: 3,
            metered_calls: 2,
            input_tokens: 2000,
            output_tokens: 400,
            reasoning_tokens: Some(100),
            memory_reads: 0,
        }
    );
    assert!(!state.waiting(&RunId("morning-1".into())));
    assert!(state.unnotified().is_empty());
    // Other specs pass through untouched.
    let mut other = request("other");
    other.spec.task = "plain".into();
    assert!(compose.think(other).await.is_err());
}

#[tokio::test]
async fn a_filling_that_keeps_failing_is_an_error_with_a_backoff() {
    let mut bad = good();
    bad.groups.clear();
    let model = Scripted::new(vec![Ok(bad.clone()), Ok(bad.clone()), Ok(bad)]);
    let (compose, state, clock, _dir) = wrapper(model.clone());
    let run = RunId("morning-2".into());
    let err = compose.think(request(&run.0)).await.unwrap_err();
    assert!(err.downcast_ref::<WidgetCheckError>().is_some());
    assert_eq!(model.tasks.lock().unwrap().len(), CALLS);
    assert!(state.waiting(&run));
    assert_eq!(state.unnotified(), vec![run.clone()]);
    state.mark_notified(&run);
    assert!(state.unnotified().is_empty());
    clock.0.fetch_add(31_000, Ordering::Relaxed);
    assert!(!state.waiting(&run));
    // A model outage is a failure too, without extra calls.
    let err = compose.think(request(&run.0)).await.unwrap_err();
    assert_eq!(err.to_string(), "script exhausted");
    assert!(state.waiting(&run));
    assert!(state.unnotified().is_empty(), "announced once per morning");
    // Research ran once; the retry reused its stored draft.
    assert_eq!(state.usage(&run).unwrap().calls, CALLS as u32 + 2);
}
