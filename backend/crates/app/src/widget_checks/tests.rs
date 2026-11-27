use std::collections::HashSet;

use cynosure_contract::{
    chat::{DecisionCard, DecisionKind, DecisionState, DoneWithoutYou, PageId, plain},
    widget::{DayGroup, DayGroupId, ProfileContext, ProfileField},
};

use super::*;
use crate::{
    assistant_work::{WorkMail, WorkPerson, WorkReceipt, WorkRun, WorkRunState, WorkScenario},
    todo::TodoStatus,
};

/// Synthetic memory: only these IDs exist.
struct Known(HashSet<Uuid>);
impl Entities for Known {
    fn exists(&self, id: Uuid) -> Result<bool> {
        Ok(self.0.contains(&id))
    }
}

const PERSON: Uuid = Uuid::from_u128(1);
const MEETING_A: Uuid = Uuid::from_u128(2);
const MEETING_B: Uuid = Uuid::from_u128(3);
const MISSING: Uuid = Uuid::from_u128(99);

fn known() -> Known {
    Known([PERSON, MEETING_A, MEETING_B].into())
}

fn codes(out: &[WidgetDiagnostic]) -> Vec<(WidgetCode, &str)> {
    out.iter()
        .map(|d| (d.code, d.pointer.as_str()))
        .collect::<Vec<_>>()
}

fn expect(out: &[WidgetDiagnostic], expected: &[(WidgetCode, &str)]) {
    assert_eq!(codes(out), expected, "{out:#?}");
    assert!(out.iter().all(|d| !d.message.is_empty()));
}

fn entity(id: Uuid, label: &str) -> TextPart {
    TextPart::Entity {
        id: ChatEntityId(id),
        label: label.into(),
    }
}

fn text(s: &str) -> TextPart {
    TextPart::Text { text: s.into() }
}

fn page(question: ChatText, extra: Option<ChatText>, caption: &str, draft: &str) -> DecisionPage {
    DecisionPage {
        id: PageId(Uuid::nil()),
        revision: 1,
        kind: DecisionKind::DraftReview,
        card: DecisionCard {
            question,
            extra,
            draft: Some(ChatDraft {
                caption: if caption.is_empty() {
                    vec![]
                } else {
                    plain(caption)
                },
                text: draft.into(),
            }),
            yes_label: "Да".into(),
            no_label: "Нет".into(),
        },
        previous_drafts: vec![],
        state: DecisionState::Pending,
        undoable: false,
        change_until: None,
        receipt: None,
        editable: None,
    }
}

fn ask_question() -> ChatText {
    vec![
        text("Спросить "),
        entity(PERSON, "Морозова"),
        text(" про срок «Облако Плюс»?"),
    ]
}

const LETTER: &str = "Добрый день! Подскажите, успеваем ли закрыть «Облако Плюс» до пятницы?";

#[test]
fn a_caption_that_adds_a_fact_passes() {
    let good = page(
        ask_question(),
        Some(plain("маржа останется 18%")),
        "",
        LETTER,
    );
    expect(&decision(&known(), &good).unwrap(), &[]);
}

#[test]
fn caption_repeating_the_heading_or_the_text_is_reported_at_its_field() {
    let bad = page(
        ask_question(),
        Some(plain("Спросить Морозова про срок")),
        "успеваем закрыть до пятницы",
        LETTER,
    );
    expect(
        &decision(&known(), &bad).unwrap(),
        &[
            (WidgetCode::RepeatedCaption, "/card/extra"),
            (WidgetCode::RepeatedCaption, "/card/draft/caption"),
        ],
    );
}

#[test]
fn caption_on_two_lines_is_reported() {
    let bad = page(
        ask_question(),
        Some(plain("маржа 18%\nскидка 5%")),
        "",
        LETTER,
    );
    expect(
        &decision(&known(), &bad).unwrap(),
        &[(WidgetCode::MultilineCaption, "/card/extra")],
    );
}

#[test]
fn result_line_without_an_object_is_reported() {
    let mut bad = page(ask_question(), None, "", LETTER);
    bad.receipt = Some(DecisionReceipt::Completed {
        action: "Не спрашиваю".into(),
        at_ms: 0,
    });
    let out = decision(&known(), &bad).unwrap();
    expect(&out, &[(WidgetCode::MissingObject, "/receipt/action")]);
    assert!(out[0].hint.as_deref().unwrap().contains("Морозову не пишу"));
    for good in ["Морозову не пишу", "Спросил Морозова", "Оффер согласован"]
    {
        bad.receipt = Some(DecisionReceipt::Completed {
            action: good.into(),
            at_ms: 0,
        });
        expect(&decision(&known(), &bad).unwrap(), &[]);
    }
}

#[test]
fn done_without_you_row_without_an_object_is_reported() {
    let body = ChatBody::Morning {
        date: "2026-12-10".into(),
        time_zone: "Europe/Moscow".into(),
        pages: vec![],
        done: vec![
            DoneWithoutYou {
                action: vec![text("Ответил "), entity(PERSON, "Морозову")],
                reason: plain("По сценарию переносов"),
                rule: "Переносы встреч".into(),
            },
            DoneWithoutYou {
                action: plain("Отправил"),
                reason: plain("По сценарию"),
                rule: "Рассылки".into(),
            },
        ],
        day: vec![],
    };
    expect(
        &message(&known(), &body).unwrap(),
        &[(WidgetCode::MissingObject, "/done/1/action")],
    );
}

fn receipt(action: ChatText, subject: Option<&str>) -> WorkReceipt {
    WorkReceipt {
        id: "synthetic".into(),
        action,
        note: vec![],
        mail: subject.map(|subject| WorkMail {
            person: WorkPerson {
                id: PERSON.to_string(),
                name: "Морозов".into(),
            },
            subject: subject.into(),
            source: "synthetic".into(),
        }),
        scenario: WorkScenario {
            title: "Переносы встреч".into(),
            rule_revision: None,
            local_reminder: false,
        },
    }
}

fn work() -> AssistantWork {
    AssistantWork {
        time_zone: "Europe/Moscow".into(),
        mail: vec![receipt(
            plain("Перенёс встречу на четверг"),
            Some("Перенос встречи по e-commerce"),
        )],
        other: vec![],
        statuses: vec![],
        archived: Default::default(),
        plan: vec![WorkRun {
            id: "plan".into(),
            at: "2026-12-10T14:50:00+03:00".into(),
            label: "Пришлю справку к встрече".into(),
            done_label: "Прислал справку к встрече".into(),
            state: WorkRunState::Planned,
            scenario: WorkScenario {
                title: "Справки к встречам".into(),
                rule_revision: None,
                local_reminder: false,
            },
        }],
    }
}

#[test]
fn question_in_a_report_row_heading_is_reported() {
    expect(&assistant_work(&known(), &work()).unwrap(), &[]);
    let mut bad = work();
    bad.mail[0].mail.as_mut().unwrap().subject = "Сдвинуть статус?".into();
    let out = assistant_work(&known(), &bad).unwrap();
    expect(
        &out,
        &[(WidgetCode::QuestionHeading, "/mail/0/mail/subject")],
    );
    assert!(out[0].hint.is_some());
}

#[test]
fn what_was_done_and_plan_lines_without_an_object_are_reported() {
    let mut bad = work();
    bad.mail[0].action = plain("Перенёс");
    bad.other.push(receipt(plain("Готово"), None));
    bad.plan[0].done_label = "Прислал".into();
    expect(
        &assistant_work(&known(), &bad).unwrap(),
        &[
            (WidgetCode::MissingObject, "/mail/0/action"),
            (WidgetCode::MissingObject, "/other/0/action"),
            (WidgetCode::MissingObject, "/plan/0/done_label"),
        ],
    );
}

fn candidates(value: serde_json::Value) -> Vec<Candidate> {
    serde_json::from_value(value).unwrap()
}

#[test]
fn task_row_with_more_than_one_link_is_reported() {
    let person = PERSON.to_string();
    let rows = candidates(serde_json::json!([
        {"source": "s", "why": "Генеральный ждёт до обеда", "date": "2026-12-10",
         "kind": "hands_only", "title": "Отправить цифры генеральному", "entity": person},
        {"source": "s", "why": "Ответить можете только вы", "date": "2026-12-10",
         "kind": "reply", "person": person},
        {"source": "s", "why": "Нужна подпись", "date": "2026-12-10",
         "kind": "hands_only", "title": "Подписать заявку https://example.test/form", "entity": person},
        {"source": "s", "why": "См. https://example.test/thread", "date": "2026-12-10",
         "kind": "reply", "person": person},
    ]));
    let out = todo_candidates(&known(), &rows).unwrap();
    expect(
        &out,
        &[
            (WidgetCode::TaskLinks, "/2/title"),
            (WidgetCode::TaskLinks, "/3/why"),
        ],
    );
    let view = TodoView {
        active: 1,
        mail: vec![],
        actions: vec![TodoRow {
            id: "a".into(),
            source: "s".into(),
            why: "Детали: https://example.test/a".into(),
            content: TodoContent::Action {
                title: "Подготовить вопросы к встрече".into(),
                entity: Some(person),
            },
            status: TodoStatus::Open,
            carried: None,
        }],
        monday: vec![],
        waiting: vec![],
        overflow: 0,
    };
    expect(
        &todos(&known(), &view).unwrap(),
        &[(WidgetCode::TaskLinks, "/actions/0/why")],
    );
}

#[test]
fn task_action_without_an_object_or_with_markup_is_reported() {
    let rows = candidates(serde_json::json!([
        {"source": "s", "why": "Срок сегодня", "date": "2026-12-10",
         "kind": "hands_only", "title": "Подписать"},
        {"source": "s", "why": "<b>Срочно</b>", "date": "2026-12-10",
         "kind": "hands_only", "title": "Подписать заявку"},
    ]));
    expect(
        &todo_candidates(&known(), &rows).unwrap(),
        &[
            (WidgetCode::MissingObject, "/0/title"),
            (WidgetCode::Markup, "/1/why"),
        ],
    );
}

fn focus(fields: &[ProfileField]) -> ProfileFocus {
    ProfileFocus {
        entity: ChatEntityId(PERSON),
        context: ProfileContext::Tasks,
        focus: fields.to_vec(),
        note: Some("Условий оффера в письме нет — если они важны, спрошу Игоря".into()),
    }
}

#[test]
fn profile_focus_outside_one_to_three_is_reported() {
    use ProfileField::*;
    expect(
        &profile(&known(), &focus(&[Due, Status, Context])).unwrap(),
        &[],
    );
    expect(
        &profile(&known(), &focus(&[])).unwrap(),
        &[(WidgetCode::FocusCount, "/focus")],
    );
    expect(
        &profile(&known(), &focus(&[Due, Status, Context, About])).unwrap(),
        &[(WidgetCode::FocusCount, "/focus")],
    );
    expect(
        &profile(&known(), &focus(&[Due, Due])).unwrap(),
        &[(WidgetCode::FocusDuplicate, "/focus/1")],
    );
}

#[test]
fn references_to_missing_entities_are_reported_everywhere() {
    let bad = page(
        vec![
            text("Спросить "),
            entity(MISSING, "Морозова"),
            text(" про срок?"),
        ],
        None,
        "",
        LETTER,
    );
    expect(
        &decision(&known(), &bad).unwrap(),
        &[(WidgetCode::UnknownEntity, "/card/question/1/id")],
    );
    let rows = candidates(serde_json::json!([
        {"source": "s", "why": "Срок сегодня", "date": "2026-12-10",
         "kind": "hands_only", "title": "Подписать заявку", "entity": "Морозов"},
        {"source": "s", "why": "Ждёт ответа", "date": "2026-12-10",
         "kind": "reply", "person": MISSING.to_string()},
    ]));
    expect(
        &todo_candidates(&known(), &rows).unwrap(),
        &[
            (WidgetCode::UnknownEntity, "/0/entity"),
            (WidgetCode::UnknownEntity, "/1/person"),
        ],
    );
    let mut report = work();
    report.mail[0].mail.as_mut().unwrap().person.id = MISSING.to_string();
    expect(
        &assistant_work(&known(), &report).unwrap(),
        &[(WidgetCode::UnknownEntity, "/mail/0/mail/person/id")],
    );
    let mut selection = focus(&[ProfileField::Due]);
    selection.entity = ChatEntityId(MISSING);
    let out = profile(&known(), &selection).unwrap();
    expect(&out, &[(WidgetCode::UnknownEntity, "/entity")]);
    assert!(out[0].hint.as_deref().unwrap().contains("email"));
}

fn group(id: &str, label: &str) -> DayGroup {
    DayGroup {
        id: DayGroupId(id.into()),
        label: label.into(),
    }
}

fn grouping() -> DayGrouping {
    DayGrouping {
        groups: vec![
            group("you", "нужны вы"),
            group("delegate", "можно поручить"),
        ],
        assignments: [
            (ChatEntityId(MEETING_A), DayGroupId("you".into())),
            (ChatEntityId(MEETING_B), DayGroupId("delegate".into())),
        ]
        .into(),
    }
}

const DAY: [ChatEntityId; 2] = [ChatEntityId(MEETING_A), ChatEntityId(MEETING_B)];

#[test]
fn day_grouping_with_more_than_four_groups_is_reported() {
    expect(&day_grouping(&known(), &grouping(), &DAY).unwrap(), &[]);
    expect(
        &day_grouping(&known(), &DayGrouping::default(), &DAY).unwrap(),
        &[],
    );
    let mut bad = grouping();
    bad.groups.extend([
        group("optional", "по желанию"),
        group("team", "команда"),
        group("external", "внешние"),
    ]);
    for (i, id) in ["optional", "team", "external"].into_iter().enumerate() {
        bad.assignments.insert(
            ChatEntityId(Uuid::from_u128(10 + i as u128)),
            DayGroupId(id.into()),
        );
    }
    let mut day = DAY.to_vec();
    day.extend((10..13).map(|i| ChatEntityId(Uuid::from_u128(i))));
    let entities = Known(
        (10..13)
            .map(Uuid::from_u128)
            .chain([MEETING_A, MEETING_B])
            .collect(),
    );
    expect(
        &day_grouping(&entities, &bad, &day).unwrap(),
        &[(WidgetCode::TooManyGroups, "/groups")],
    );
}

#[test]
fn day_grouping_without_legend_labels_is_reported() {
    let mut bad = grouping();
    bad.groups[1].label = "  ".into();
    bad.groups.push(group("again", "Нужны  вы"));
    bad.assignments
        .insert(ChatEntityId(MEETING_B), DayGroupId("again".into()));
    expect(
        &day_grouping(&known(), &bad, &DAY).unwrap(),
        &[
            (WidgetCode::GroupLabel, "/groups/1/label"),
            (WidgetCode::GroupLabel, "/groups/2/label"),
            (WidgetCode::GroupAssignment, "/groups/1"),
        ],
    );
}

#[test]
fn day_grouping_assignments_must_match_the_day_and_the_legend() {
    let mut bad = grouping();
    bad.assignments
        .insert(ChatEntityId(MEETING_B), DayGroupId("missing".into()));
    bad.assignments
        .insert(ChatEntityId(MISSING), DayGroupId("you".into()));
    let missing = format!("/assignments/{MISSING}");
    let moved = format!("/assignments/{MEETING_B}");
    expect(
        &day_grouping(&known(), &bad, &DAY).unwrap(),
        &[
            (WidgetCode::GroupAssignment, moved.as_str()),
            (WidgetCode::UnknownEntity, missing.as_str()),
            (WidgetCode::GroupAssignment, missing.as_str()),
            (WidgetCode::GroupAssignment, "/groups/1"),
        ],
    );
}

#[test]
fn diagnostics_serialize_for_the_agent_with_pointer_and_hint() {
    let bad = page(ask_question(), Some(plain("Спросить Морозова")), "", LETTER);
    let out = decision(&known(), &bad).unwrap();
    let json = serde_json::to_value(&out).unwrap();
    assert_eq!(json[0]["code"], "repeated_caption");
    assert_eq!(json[0]["pointer"], "/card/extra");
    assert!(json[0]["hint"].is_string());
    let err = into_result(out).unwrap_err().to_string();
    assert!(
        err.contains("/card/extra: ") && err.contains("Hint: "),
        "{err}"
    );
}

#[test]
fn prompt_selects_fields_for_the_opening_context() {
    use prompt::{Widget, focus_order, for_widget};
    let tasks = for_widget("Trusted task", Widget::Profile(ProfileContext::Tasks));
    let calendar = for_widget("Trusted task", Widget::Profile(ProfileContext::Calendar));
    assert!(tasks.starts_with("Trusted task\n\nWidget rules"));
    assert!(tasks.contains("due date") && !tasks.contains("agenda and what"));
    assert!(calendar.contains("agenda") && !calendar.contains("due date"));
    for context in [
        ProfileContext::General,
        ProfileContext::Calendar,
        ProfileContext::Tasks,
    ] {
        assert!(FOCUS.contains(&focus_order(context).len()));
    }
    for rule in [
        "never questions",
        "one to three fields",
        "at most four groups",
        "one link",
        "never invent",
        "pointer and a hint",
    ] {
        assert!(prompt::RULES.contains(rule), "{rule}");
    }
}
