//! A morning summary on synthetic data passes every widget check.
use std::{
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};

use chrono::DateTime;
use cynosure_contract::{
    channel::RunId,
    chat::{ChatBody, ChatEntityId, TextPart, plain},
    clock::Clock,
    flow::{Flow, Node, Trigger},
    plugin::NodeKey,
    slot::{Slot, SlotChange},
    types::{EntityId, Value},
    widget::{DayGroup, DayGroupId, DayGrouping, ProfileContext, ProfileFocus, WidgetCode},
};
use cynosure_flow_executor::{Start, Status};
use uuid::Uuid;

use super::{WidgetCheckError, prompt::focus_order};
use crate::{
    NoModel, UserHost, UserStorage, api,
    assistant_work::{
        self, WorkEvidence, WorkPerson,
        receipts::{CompletedEffect, RuleProvenance, record_completed_effect},
    },
    morning_digest, scheduler,
    todo::Candidate,
    web_ask,
};

struct TestClock(AtomicI64);
impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::Relaxed)
    }
}

fn manual(key: NodeKey) -> Flow {
    Flow {
        trigger: Trigger::Manual,
        entry: "entry".into(),
        nodes: [(
            "entry".into(),
            Node::Plugin {
                node: key,
                add_approval: false,
                overrides: vec![],
            },
        )]
        .into(),
        control_edges: Default::default(),
        data_edges: vec![],
    }
}

fn ms(at: &str) -> i64 {
    DateTime::parse_from_rfc3339(at).unwrap().timestamp_millis()
}

fn set(host: &UserHost, entity: &EntityId, name: &str, type_id: &str, fields: &[(&str, Value)]) {
    host.memory
        .apply_trusted_slot(
            "synthetic:fixture",
            SlotChange::Set {
                entity: entity.clone(),
                name: name.try_into().unwrap(),
                slot: Slot {
                    type_id: type_id.into(),
                    value: Value::Record(
                        fields
                            .iter()
                            .map(|(k, v)| ((*k).into(), v.clone()))
                            .collect(),
                    ),
                },
            },
        )
        .unwrap();
}

fn uuid(id: &EntityId) -> Uuid {
    Uuid::parse_str(&id.0).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn synthetic_morning_summary_has_no_widget_check_errors() {
    let zone = chrono_tz::Europe::Moscow;
    let clock = Arc::new(TestClock(AtomicI64::new(ms("2026-12-10T08:00:00+03:00"))));
    std::fs::create_dir_all("tmp").unwrap();
    let dir = tempfile::tempdir_in("tmp").unwrap();
    let storage = UserStorage::new(dir.path().join("widget-checks.sqlite"), clock.clone())
        .unwrap()
        .with_scheduler(
            scheduler::Config::new(
                zone.name(),
                [(morning_digest::EVENT.into(), Some(morning_digest::flow()))].into(),
            )
            .unwrap(),
        );
    let host = UserHost::open(&storage, Arc::new(NoModel), |_| Ok(())).unwrap();

    host.memory
        .put_source("synthetic:fixture", "Синтетические люди и встречи")
        .unwrap();
    let person = host.memory.reserve_entity("synthetic", "morozov").unwrap();
    set(
        &host,
        &person,
        "corporate",
        "Contact",
        &[("email", Value::Text("morozov@example.invalid".into()))],
    );
    let mut meetings = vec![];
    for (key, title, start, end) in [
        (
            "standup",
            "Планёрка команды",
            "2026-12-10T10:00:00+03:00",
            "2026-12-10T10:30:00+03:00",
        ),
        (
            "budget",
            "Бюджет и прогноз",
            "2026-12-10T15:00:00+03:00",
            "2026-12-10T16:00:00+03:00",
        ),
    ] {
        let meeting = host.memory.reserve_entity("synthetic", key).unwrap();
        set(
            &host,
            &meeting,
            "meeting",
            "Meeting",
            &[
                ("summary", Value::Text(title.into())),
                ("start", Value::Time(start.into())),
                ("end", Value::Time(end.into())),
            ],
        );
        meetings.push(ChatEntityId(uuid(&meeting)));
    }
    let inbox = "demo:inbox.csv:1";
    host.memory
        .put_source(
            inbox,
            &serde_json::json!({
                "from_name": "Игорь Морозов",
                "from_email": "morozov@example.invalid",
                "subject": "Перенос встречи по e-commerce",
                "body": "Синтетическое письмо: давайте перенесём встречу на четверг.",
                "received": "2026-12-10 07:40",
            })
            .to_string(),
        )
        .unwrap();

    // Tasks are rejected with diagnostics, then admitted once fixed.
    let id = person.0.clone();
    let task = |title: &str| -> Vec<Candidate> {
        serde_json::from_value(serde_json::json!([
            {"source": "synthetic:fixture", "why": "Генеральный ждёт цифры до обеда",
             "date": "2026-12-10", "kind": "hands_only", "title": title, "entity": id},
            {"source": inbox, "why": "Ответить можете только вы",
             "date": "2026-12-10", "kind": "reply", "person": id},
        ]))
        .unwrap()
    };
    let rejected = host
        .admit_todos(task("Отправить https://example.invalid/report"), zone)
        .unwrap_err();
    let rejected = rejected.downcast_ref::<WidgetCheckError>().unwrap();
    assert_eq!(rejected.0.len(), 1, "{:?}", rejected.0);
    assert_eq!(rejected.0[0].code, WidgetCode::TaskLinks);
    assert_eq!(rejected.0[0].pointer, "/0/title");
    host.admit_todos(task("Отправить цифры генеральному"), zone)
        .unwrap();

    let morozov = WorkPerson {
        id: person.0.clone(),
        name: "Игорь Морозов".into(),
    };
    for (key, action, evidence) in [
        (
            "mail",
            vec![
                TextPart::Text {
                    text: "Перенёс встречу с ".into(),
                },
                TextPart::Entity {
                    id: ChatEntityId(uuid(&person)),
                    label: "Морозовым".into(),
                },
                TextPart::Text {
                    text: " на четверг".into(),
                },
            ],
            WorkEvidence::Mail {
                person: morozov.clone(),
                source: inbox.into(),
            },
        ),
        (
            "status",
            plain("Принял статус по релизу"),
            WorkEvidence::Status { person: morozov },
        ),
        (
            "archive",
            plain("Убрал рассылку в архив"),
            WorkEvidence::Archive {
                category: "Рассылки".into(),
            },
        ),
    ] {
        record_completed_effect(
            &host,
            &CompletedEffect {
                id: format!("synthetic/{key}"),
                completed_at_ms: ms("2026-12-10T12:00:00+03:00"),
                action,
                reason: plain("По сценарию переносов встреч"),
                rule: RuleProvenance {
                    id: "synthetic-rule".into(),
                    revision: "1".into(),
                    label: "Переносы встреч".into(),
                },
                evidence: Some(evidence),
            },
        )
        .await
        .unwrap();
    }

    let ask = RunId("synthetic-ask".into());
    host.start(
        ask.clone(),
        manual(web_ask::registration().key),
        Start::Manual(
            [(
                "draft".into(),
                web_ask::draft_value(api::MessageDraft {
                    recipient: "Игорь Морозов".into(),
                    text: "Добрый день! Успеваем закрыть «Облако Плюс» до пятницы?".into(),
                }),
            )]
            .into(),
        ),
    )
    .await
    .unwrap();
    host.poll_run(&ask).await.unwrap();

    let create = RunId("synthetic-schedule".into());
    host.start(
        create.clone(),
        manual(NodeKey {
            plugin: scheduler::PLUGIN.into(),
            name: "create".into(),
        }),
        Start::Manual(
            [
                ("event".into(), Value::Text(morning_digest::EVENT.into())),
                ("expression".into(), Value::Text("30 8 * * *".into())),
            ]
            .into(),
        ),
    )
    .await
    .unwrap();
    let driver = tokio::spawn({
        let host = host.clone();
        async move { host.drive().await }
    });
    let mut created = false;
    for _ in 0..400 {
        created = matches!(
            host.status(&create).await.unwrap(),
            Status::Completed { .. }
        );
        if created {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(created);
    let morning = |date: &str| {
        host.chat
            .history(None, 100)
            .unwrap()
            .messages
            .into_iter()
            .find(|m| matches!(&m.body, ChatBody::Morning { date: d, .. } if d == date))
    };
    let mut mornings = vec![];
    for (date, at) in [
        ("2026-12-10", "2026-12-10T08:30:00+03:00"),
        ("2026-12-11", "2026-12-11T08:30:00+03:00"),
    ] {
        clock.0.store(ms(at), Ordering::Relaxed);
        for _ in 0..400 {
            if morning(date).is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        mornings.push(morning(date).unwrap());
    }
    driver.abort();
    let _ = driver.await;

    assert!(!mornings[0].body.pages().is_empty());
    let ChatBody::Morning { done, .. } = &mornings[1].body else {
        unreachable!()
    };
    assert_eq!(done.len(), 3);
    let reader = host.memory.reader();
    let date = "2026-12-11".parse().unwrap();
    let utc = |at: &str| DateTime::parse_from_rfc3339(at).unwrap().to_utc();
    let work = assistant_work::report(
        &host,
        zone,
        date,
        Some(utc("2026-12-10T08:30:00+03:00")),
        utc("2026-12-11T08:30:00+03:00"),
    )
    .await
    .unwrap();
    assert_eq!((work.mail.len(), work.statuses.len()), (1, 1));
    assert!(!work.plan.is_empty());
    let todos = host.todo.view(date).unwrap();
    assert_eq!((todos.mail.len(), todos.actions.len()), (1, 1));
    let focus = ProfileFocus {
        entity: ChatEntityId(uuid(&person)),
        context: ProfileContext::Tasks,
        focus: focus_order(ProfileContext::Tasks).to_vec(),
        note: None,
    };
    let grouping = DayGrouping {
        groups: vec![
            DayGroup {
                id: DayGroupId("you".into()),
                label: "нужны вы".into(),
            },
            DayGroup {
                id: DayGroupId("delegate".into()),
                label: "можно поручить".into(),
            },
        ],
        assignments: [
            (meetings[1], DayGroupId("you".into())),
            (meetings[0], DayGroupId("delegate".into())),
        ]
        .into(),
    };
    let mut out = vec![];
    for morning in &mornings {
        out.extend(super::message(&reader, &morning.body).unwrap());
    }
    out.extend(super::todos(&reader, &todos).unwrap());
    out.extend(super::assistant_work(&reader, &work).unwrap());
    out.extend(super::profile(&reader, &focus).unwrap());
    out.extend(super::day_grouping(&reader, &grouping, &meetings).unwrap());
    assert!(out.is_empty(), "{out:#?}");
}
