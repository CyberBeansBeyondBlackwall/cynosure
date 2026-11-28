use std::collections::HashSet;

use cynosure_contract::{
    chat::{
        ChatEntityId, DecisionCard, DecisionKind, DecisionState, DoneWithoutYou, PageId, plain,
    },
    widget::{ProfileContext, ProfileField},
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
                scenario: None,
            }),
            yes_label: "Да".into(),
            no_label: "Нет".into(),
            yes_outcome: None,
            no_outcome: None,
            yes_not_done: None,
            no_not_done: None,
        },
        previous_drafts: vec![],
        state: DecisionState::Pending,
        undoable: false,
        change_until: None,
        respond_by: None,
        receipt: None,
        editable: None,
        repeats: None,
        requester_plural: None,
    }
}

fn ask_question() -> ChatText {
    vec![
        text("Спросить "),
        entity(PERSON, "Макетова"),
        text(" про срок «Северный Контур»?"),
    ]
}

const LETTER: &str = "Добрый день! Подскажите, успеваем ли закрыть «Северный Контур» до пятницы?";

#[test]
fn a_caption_that_adds_a_fact_passes() {
    let good = page(
        ask_question(),
        Some(plain("маржа останется 21%")),
        "",
        LETTER,
    );
    expect(&decision(&known(), &good).unwrap(), &[]);
}

#[test]
fn new_outcome_phrases_are_checked_at_each_answer_field() {
    let question = plain("Дать доступ к CRM?");
    expect(
        &decision_outcomes(&question, Some("Выдам доступ"), Some("Отклонено")),
        &[],
    );
    expect(
        &decision_outcomes(&question, Some("Не буду дать ДОСТУП к CRM"), None),
        &[
            (WidgetCode::DecisionOutcome, "/card/yes_outcome"),
            (WidgetCode::DecisionOutcome, "/card/no_outcome"),
        ],
    );
    let at_limit = "я".repeat(30);
    expect(
        &decision_outcomes(&question, Some(&at_limit), Some("Откажу Сергею")),
        &[],
    );
    for invalid in ["  ", "Откажу\nСергею", &"я".repeat(31)] {
        expect(
            &decision_outcomes(&question, Some("Выдам доступ"), Some(invalid)),
            &[(WidgetCode::DecisionOutcome, "/card/no_outcome")],
        );
    }
    expect(
        &decision_outcomes(&question, Some("<b>Выдам доступ</b>"), Some("Отклонено")),
        &[(WidgetCode::Markup, "/card/yes_outcome")],
    );
}

#[test]
fn delay_phrase_is_required_for_each_action_outcome() {
    let question = plain("Дать доступ к CRM?");
    let outcomes = [Some("Выдам доступ"), Some("Откажу Сергею")];
    expect(
        &decision_not_done(
            &question,
            outcomes,
            [Some("Ещё не выдал доступ"), Some("Ещё не отказал Сергею")],
        ),
        &[],
    );
    expect(
        &decision_not_done(&question, outcomes, [None, Some("Отказал Сергею")]),
        &[
            (WidgetCode::DecisionOutcome, "/card/yes_not_done"),
            (WidgetCode::DecisionOutcome, "/card/no_not_done"),
        ],
    );
    expect(
        &decision_not_done(
            &question,
            [Some("Принято"), Some("Отклонено")],
            [None, None],
        ),
        &[],
    );
}

#[test]
fn published_cards_allow_missing_outcome_phrases_but_check_present_values() {
    let mut saved = page(ask_question(), None, "", LETTER);
    expect(&decision(&known(), &saved).unwrap(), &[]);
    saved.card.no_outcome = Some("".into());
    saved.card.yes_not_done = Some("<b>Ещё не выдал доступ</b>".into());
    expect(
        &decision(&known(), &saved).unwrap(),
        &[
            (WidgetCode::DecisionOutcome, "/card/no_outcome"),
            (WidgetCode::Markup, "/card/yes_not_done"),
        ],
    );
}

#[test]
fn caption_repeating_the_heading_or_the_text_is_reported_at_its_field() {
    let bad = page(
        ask_question(),
        Some(plain("Спросить Макетова про срок")),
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
        Some(plain("маржа 21%\nскидка 5%")),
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
    assert!(out[0].hint.as_deref().unwrap().contains("Макетову не пишу"));
    for good in ["Макетову не пишу", "Спросил Макетова", "Оффер согласован"]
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
                action: vec![text("Ответил "), entity(PERSON, "Макетову")],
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
        day_groups: vec![],
        summary: None,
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
                id: Some(PERSON.to_string()),
                name: "Макетов".into(),
            },
            subject: subject.into(),
            source: "synthetic".into(),
        }),
        scenario: WorkScenario {
            title: "Переносы встреч".into(),
            rule_revision: None,
            name: None,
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
        folded: vec![],
        plan: vec![WorkRun {
            id: "plan".into(),
            at: "2026-12-10T14:50:00+03:00".into(),
            label: "Пришлю справку к встрече".into(),
            done_label: "Прислал справку к встрече".into(),
            state: WorkRunState::Planned,
            scenario: WorkScenario {
                title: "Справки к встречам".into(),
                rule_revision: None,
                name: None,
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
        note: Some("Условий оффера в письме нет — если они важны, спрошу Дениса".into()),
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
            entity(MISSING, "Макетова"),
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
         "kind": "hands_only", "title": "Подписать заявку", "entity": "Макетов"},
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
    report.mail[0].mail.as_mut().unwrap().person.id = Some(MISSING.to_string());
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

fn group(label: &str) -> DayGroup {
    DayGroup {
        label: label.into(),
    }
}

fn meeting(title: &str, group: Option<u8>) -> DayEntry {
    DayEntry::Meeting {
        title: title.into(),
        start: "2026-12-10T10:00:00+03:00".into(),
        end: "2026-12-10T10:30:00+03:00".into(),
        group,
    }
}

fn grouped_day() -> (Vec<DayEntry>, Vec<DayGroup>) {
    (
        vec![
            meeting("Планёрка", Some(0)),
            DayEntry::Free {
                start: "2026-12-10T10:30:00+03:00".into(),
                end: "2026-12-10T11:00:00+03:00".into(),
            },
            meeting("Бюджет", Some(1)),
            meeting("Обед", None),
        ],
        vec![group("нужны вы"), group("можно поручить")],
    )
}

#[test]
fn day_grouping_with_more_than_four_groups_is_reported() {
    let (day, groups) = grouped_day();
    expect(&day_grouping(&day, &groups), &[]);
    expect(&day_grouping(&[meeting("Обед", None)], &[]), &[]);
    let mut day = day;
    let mut groups = groups;
    for (i, label) in ["по желанию", "команда", "внешние"].into_iter().enumerate()
    {
        groups.push(group(label));
        day.push(meeting(label, Some(2 + i as u8)));
    }
    expect(
        &day_grouping(&day, &groups),
        &[(WidgetCode::TooManyGroups, "/day_groups")],
    );
}

#[test]
fn day_grouping_without_legend_labels_is_reported() {
    let (mut day, mut groups) = grouped_day();
    groups[1].label = "  ".into();
    groups.push(group("Нужны  вы"));
    day[2] = meeting("Бюджет", Some(2));
    expect(
        &day_grouping(&day, &groups),
        &[
            (WidgetCode::GroupLabel, "/day_groups/1/label"),
            (WidgetCode::GroupLabel, "/day_groups/2/label"),
            (WidgetCode::GroupAssignment, "/day_groups/1"),
        ],
    );
}

#[test]
fn day_grouping_meetings_must_name_declared_groups() {
    let (mut day, groups) = grouped_day();
    day[2] = meeting("Бюджет", Some(5));
    expect(
        &day_grouping(&day, &groups),
        &[
            (WidgetCode::GroupAssignment, "/day/2/group"),
            (WidgetCode::GroupAssignment, "/day_groups/1"),
        ],
    );
}

#[test]
fn morning_message_checks_its_published_day_grouping() {
    let (mut day, groups) = grouped_day();
    day[0] = meeting("Планёрка", Some(3));
    let body = ChatBody::Morning {
        date: "2026-12-10".into(),
        time_zone: "Europe/Moscow".into(),
        pages: vec![],
        done: vec![],
        day,
        day_groups: groups,
        summary: None,
    };
    expect(
        &message(&known(), &body).unwrap(),
        &[
            (WidgetCode::GroupAssignment, "/day/0/group"),
            (WidgetCode::GroupAssignment, "/day_groups/0"),
        ],
    );
}

#[test]
fn diagnostics_serialize_for_the_agent_with_pointer_and_hint() {
    let bad = page(ask_question(), Some(plain("Спросить Макетова")), "", LETTER);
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

#[test]
fn mail_title_asks_about_a_concrete_action() {
    for invalid in [
        "Согласовать скидку 9%",
        "Согласовать?",
        "Скидка 9%?",
        "Проверить письмо?",
        "Отметить письмо для ручной проверки?",
        "Подтвердить действие?",
    ] {
        expect(
            &mail_card(&known(), &plain(invalid), None, LETTER).unwrap(),
            &[(WidgetCode::DecisionQuestion, "/card/question")],
        );
    }

    expect(
        &mail_card(&known(), &ask_question(), None, LETTER).unwrap(),
        &[],
    );
    let discount = plain("Согласовать скидку 9% «Линия-Маркет»?");
    expect(&mail_card(&known(), &discount, None, LETTER).unwrap(), &[]);
    expect(
        &mail_card(&known(), &discount, Some(&plain("скидка 9%")), LETTER).unwrap(),
        &[(WidgetCode::RepeatedCaption, "/card/extra")],
    );
    expect(
        &mail_card(
            &known(),
            &discount,
            Some(&plain("успеваем закрыть до пятницы")),
            LETTER,
        )
        .unwrap(),
        &[(WidgetCode::RepeatedCaption, "/card/extra")],
    );
}

#[test]
fn mail_titles_check_visible_length_clauses_and_repeated_details() {
    let at_limit = format!("Согласовать {}?", "я".repeat(47));
    assert_eq!(at_limit.chars().count(), 60);
    expect(
        &mail_card(&known(), &plain(&at_limit), None, "").unwrap(),
        &[],
    );
    for invalid in [
        at_limit.replacen('?', "я?", 1),
        "Согласовать оффер, чтобы Глеб вышел в июне?".into(),
        "Подготовить и согласовать КП для клиента?".into(),
        "Согласовать оффер. Дать доступ к CRM?".into(),
    ] {
        expect(
            &mail_card(&known(), &plain(invalid), None, "").unwrap(),
            &[(WidgetCode::DecisionQuestion, "/card/question")],
        );
    }

    let title = plain("Перенести созвон с Ириной Т. на 20 декабря?");
    expect(&mail_card(&known(), &title, None, "").unwrap(), &[]);
    expect(
        &mail_card(
            &known(),
            &title,
            Some(&plain("20 декабря утром клиент пришлёт смету")),
            "",
        )
        .unwrap(),
        &[(WidgetCode::RepeatedCaption, "/card/extra")],
    );
}
