//! Typed read-only chat output. The agent picks the view and its optional
//! presentation details; the host resolves the facts from the user's data.
use std::collections::{BTreeMap, HashMap};

use chrono::{Days, NaiveDate};
use cynosure_contract::{
    chat::{ChatDay, ChatEntityId, ChatWidget, DAY_GROUPS_MAX, DayGroup},
    think::{ChatAnswer, Think, ThinkRequest},
    types::{EntityId, Type, Value},
    widget::{ProfileField, ProfileFocus, WidgetCode, WidgetDiagnostic},
};
use serde::Deserialize;
use serde_json::{Value as Json, json};
use uuid::Uuid;

use crate::{
    Error, Result, UserHost, morning_digest,
    widget_checks::{self, WidgetCheckError, prompt},
};

const TASK: &str = "For an ordinary answer, prefer a widget when the user asks to see a day of meetings, their task lists, one entity's profile, or existing scenarios. Set kind to widget, value to an empty string, and choose the appropriate widget variant. For every other reply set widget to null and follow the other routes normally.
- day: choose the Day widget when the user asks to see a whole day of their calendar, schedule or meetings. Requests like “show yesterday’s schedule” and «открой календарь на завтра» ask for this view. Use it even for days with no meetings. Resolve the civil date (YYYY-MM-DD) against local_time and time_zone, and use find_entities with typed time bounds when available: the meeting slot has type Meeting, and its start must be before the next local midnight and its end after the requested local midnight. Page as needed. The host fills in every meeting of that date. Supply groups only when meaningful; for each give a short label and the exact entity UUIDs in that group. An empty groups list displays the day ungrouped. Use text for a narrower question about particular meetings or for a date you cannot resolve.
- tasks: show the current task widget; lists: show the Monday and waiting lists. Use text for questions those views do not answer.
- entity: use an existing entity UUID and one to three focus fields. Use note only when it adds an actionable fact.
- scenarios: choose this list when the user asks to see existing automation workflows or rules. Use scenario to show a specific named workflow by its exact name from scenarios. Viewing a scenario leaves its configuration and runs unchanged.
For a widget check failure, correct the located fields, or give an ordinary grounded text reply if that view cannot answer the user's question.";

pub(super) fn explicit_calendar_day(text: &str, today: NaiveDate) -> Option<NaiveDate> {
    let text = text.to_lowercase();
    let words: Vec<_> = text
        .split_whitespace()
        .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric()))
        .filter(|word| !word.is_empty())
        .collect();
    let command = words
        .iter()
        .copied()
        .find(|word| !matches!(*word, "please" | "пожалуйста"))?;
    if !matches!(
        command,
        "show" | "display" | "open" | "покажи" | "покажите" | "открой" | "откройте"
    ) {
        return None;
    }
    if !words
        .iter()
        .any(|word| matches!(*word, "calendar" | "календарь"))
        || words
            .iter()
            .any(|word| matches!(*word, "and" | "then" | "и" | "затем"))
    {
        return None;
    }
    let mut days = words.iter().filter_map(|word| match *word {
        "yesterday" | "yesterday's" | "вчера" => today.checked_sub_days(Days::new(1)),
        "today" | "today's" | "сегодня" => Some(today),
        "tomorrow" | "tomorrow's" | "завтра" => today.checked_add_days(Days::new(1)),
        "позавчера" => today.checked_sub_days(Days::new(2)),
        "послезавтра" => today.checked_add_days(Days::new(2)),
        at if at.len() == 10 => at.parse::<NaiveDate>().ok(),
        _ => None,
    });
    let day = days.next()?;
    days.all(|other| other == day).then_some(day)
}

pub(super) fn guidance(task: &str, calendar_day: Option<NaiveDate>) -> String {
    let mut task = format!("{task}\n\n{TASK}");
    if let Some(date) = calendar_day {
        task.push_str(&format!(
            "\nThis request opens the calendar for {date}. Return kind widget with the day variant, that date, and an empty groups list unless you have a useful grouping."
        ));
    }
    prompt::for_widgets(
        &task,
        &[
            prompt::Widget::Day,
            prompt::Widget::Task,
            prompt::Widget::Profile(Default::default()),
        ],
    )
}

fn list(ty: Type) -> Type {
    Type::List(Box::new(ty))
}

pub(super) fn response_type(calendar_day: Option<NaiveDate>) -> Type {
    let group = Type::Record(
        [
            ("label".into(), Type::Text),
            ("meetings".into(), list(Type::EntityRef)),
        ]
        .into(),
    );
    let profile_fields = Type::Sum(
        ["about", "agenda", "context", "due", "status"]
            .map(|field| (field.into(), None))
            .into(),
    );
    let mut variants = BTreeMap::from([
        (
            "day".into(),
            Some(Type::Record(
                [("date".into(), Type::Text), ("groups".into(), list(group))].into(),
            )),
        ),
        ("tasks".into(), None),
        ("lists".into(), None),
        (
            "entity".into(),
            Some(Type::Record(
                [
                    ("entity".into(), Type::EntityRef),
                    ("focus".into(), list(profile_fields)),
                    ("note".into(), Type::Optional(Box::new(Type::Text))),
                ]
                .into(),
            )),
        ),
        ("scenarios".into(), None),
        (
            "scenario".into(),
            Some(Type::Record([("name".into(), Type::Text)].into())),
        ),
    ]);
    if calendar_day.is_some() {
        variants.retain(|variant, _| variant == "day");
    }
    let widget = Type::Sum(variants);
    let widget = if calendar_day.is_some() {
        widget
    } else {
        Type::Optional(Box::new(widget))
    };
    Type::Record(
        [
            ("kind".into(), Type::Text),
            ("value".into(), Type::Text),
            ("widget".into(), widget),
        ]
        .into(),
    )
}

pub(super) fn scenario_candidates(host: &UserHost) -> Result<BTreeMap<String, Option<String>>> {
    Ok(host
        .chat_scenarios()?
        .into_iter()
        .filter(|change| change.latest)
        .map(|change| (change.name, change.title))
        .collect())
}

#[derive(Deserialize)]
#[serde(
    tag = "variant",
    content = "payload",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum Selection {
    Day {
        date: String,
        groups: Vec<Group>,
    },
    Tasks,
    Lists,
    Entity {
        entity: EntityId,
        focus: Vec<ProfileField>,
        note: Option<String>,
    },
    Scenarios,
    Scenario {
        name: String,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Group {
    label: String,
    meetings: Vec<EntityId>,
}

pub(super) enum Reply {
    Ordinary(ChatAnswer),
    Widget(ChatWidget),
    InvalidWidget,
}

pub(super) async fn answer(
    host: &UserHost,
    think: &dyn Think,
    mut request: ThinkRequest,
    scenarios: &BTreeMap<String, Option<String>>,
    calendar_day: Option<NaiveDate>,
) -> Result<Reply> {
    let task = request.spec.task.clone();
    for attempt in 0..widget_checks::FILLING_ATTEMPTS {
        let answer = think.chat(request.clone()).await?;
        let ChatAnswer::Reply(Value::Record(fields)) = &answer else {
            return Ok(if calendar_day.is_some() {
                Reply::InvalidWidget
            } else {
                Reply::Ordinary(answer)
            });
        };
        if calendar_day.is_none()
            && !matches!(fields.get("kind"), Some(Value::Text(kind)) if kind == "widget")
        {
            return Ok(Reply::Ordinary(answer));
        }
        let filling = fields.get("widget").and_then(widget_json);
        let checked = match filling.as_ref() {
            Some(value) => match serde_json::from_value(value.clone()) {
                Ok(selection) => fill(host, selection, scenarios, calendar_day),
                Err(_) => Err(invalid_widget()),
            },
            None => Err(invalid_widget()),
        };
        match checked {
            Ok(widget) => return Ok(Reply::Widget(widget)),
            Err(error) => match error.downcast::<WidgetCheckError>() {
                Ok(error) if attempt + 1 < widget_checks::FILLING_ATTEMPTS => {
                    request.spec.task = widget_checks::filling_feedback(&task, &filling, &error.0);
                }
                Ok(_) => return Ok(Reply::InvalidWidget),
                Err(error) => return Err(error),
            },
        }
    }
    unreachable!("a widget filling always ends at its final attempt")
}

fn widget_json(value: &Value) -> Option<Json> {
    let value = match value {
        Value::Optional(Some(value)) => value.as_ref(),
        value => value,
    };
    let Value::Sum { variant, payload } = value else {
        return None;
    };
    Some(match payload {
        Some(payload) => json!({"variant": variant, "payload": payload_json(payload)?}),
        None => json!({"variant": variant}),
    })
}

fn payload_json(value: &Value) -> Option<Json> {
    Some(match value {
        Value::Text(text) => json!(text),
        Value::EntityRef(id) => json!(id),
        Value::Optional(None) => Json::Null,
        Value::Optional(Some(value)) => payload_json(value)?,
        Value::Sum {
            variant,
            payload: None,
        } => json!(variant),
        Value::Record(fields) => Json::Object(
            fields
                .iter()
                .map(|(key, value)| Some((key.clone(), payload_json(value)?)))
                .collect::<Option<_>>()?,
        ),
        Value::List(items) => Json::Array(items.iter().map(payload_json).collect::<Option<_>>()?),
        _ => return None,
    })
}

fn rejected(code: WidgetCode, pointer: impl Into<String>, problem: &str, hint: &str) -> Error {
    Box::new(WidgetCheckError(vec![WidgetDiagnostic {
        code,
        pointer: pointer.into(),
        message: problem.into(),
        hint: Some(hint.into()),
    }]))
}

fn invalid_widget() -> Error {
    rejected(
        WidgetCode::UnknownRecord,
        "",
        "No valid widget selection was submitted.",
        "Supply the typed widget variant and its fields, or choose an ordinary text reply.",
    )
}

fn fill(
    host: &UserHost,
    selection: Selection,
    scenarios: &BTreeMap<String, Option<String>>,
    calendar_day: Option<NaiveDate>,
) -> Result<ChatWidget> {
    Ok(match selection {
        Selection::Day { date, groups } => {
            let date = calendar_day.map_or(date, |expected| expected.to_string());
            ChatWidget::Day {
                day: day(host, &date, groups)?,
            }
        }
        _ if calendar_day.is_some() => return Err(invalid_widget()),
        Selection::Tasks => ChatWidget::Tasks,
        Selection::Lists => ChatWidget::Lists,
        Selection::Entity {
            entity,
            focus,
            note,
        } => {
            let unavailable = || {
                rejected(
                    WidgetCode::UnknownEntity,
                    "/payload/entity",
                    "The requested entity has no available profile.",
                    "Use the exact existing entity UUID returned by memory, or answer in text.",
                )
            };
            let profile = ProfileFocus {
                entity: ChatEntityId(Uuid::parse_str(&entity.0).map_err(|_| unavailable())?),
                context: Default::default(),
                focus,
                note,
            };
            let reader = host.memory.reader();
            let mut diagnostics = widget_checks::profile(&reader, &profile)?;
            for diagnostic in &mut diagnostics {
                diagnostic.pointer = format!("/payload{}", diagnostic.pointer);
            }
            widget_checks::into_result(diagnostics)?;
            let details = crate::web::entity_profile::read(
                &reader,
                &entity,
                profile.context,
                &profile.focus,
            )?
            .ok_or_else(unavailable)?;
            ChatWidget::Entity {
                profile,
                label: details.name.text,
            }
        }
        Selection::Scenarios => ChatWidget::Scenarios { name: None },
        Selection::Scenario { name } => {
            if !scenarios.contains_key(&name) {
                return Err(rejected(
                    WidgetCode::UnknownRecord,
                    "/payload/name",
                    "The scenario name does not match an existing scenario.",
                    "Use the exact name from scenarios, or choose the list of scenarios.",
                ));
            }
            ChatWidget::Scenarios { name: Some(name) }
        }
    })
}

fn day(host: &UserHost, date: &str, groups: Vec<Group>) -> Result<ChatDay> {
    let invalid_date = || {
        rejected(
            WidgetCode::UnknownRecord,
            "/payload/date",
            "The Day needs a valid civil date.",
            "Use YYYY-MM-DD, interpreting relative dates from local_time and time_zone.",
        )
    };
    let civil: NaiveDate = date.parse().map_err(|_| invalid_date())?;
    let tomorrow = civil.succ_opt().ok_or_else(invalid_date)?;
    if date.len() != 10 || date != civil.to_string() {
        return Err(invalid_date());
    }
    let zone = host.chat_time_zone;
    let start = morning_digest::local_midnight(zone, civil).map_err(|_| invalid_date())?;
    let end = morning_digest::local_midnight(zone, tomorrow).map_err(|_| invalid_date())?;
    // Check the shared four-group limit before narrowing the group index.
    if groups.len() > DAY_GROUPS_MAX {
        return Err(rejected(
            WidgetCode::TooManyGroups,
            "/payload/groups",
            "The Day has more than four groups.",
            "Keep at most four groups or leave the Day ungrouped.",
        ));
    }
    let reader = host.memory.reader();
    let mut meetings = morning_digest::meetings_overlapping(&reader, start, end)?;
    let mut by_entity: HashMap<_, _> = meetings.iter_mut().map(|(id, m)| (&*id, m)).collect();
    let mut legend = Vec::new();
    for (group, fill) in groups.into_iter().enumerate() {
        for (i, entity) in fill.meetings.into_iter().enumerate() {
            let pointer = || format!("/payload/groups/{group}/meetings/{i}");
            let Some(meeting) = by_entity.get_mut(&entity) else {
                return Err(rejected(
                    WidgetCode::UnknownRecord,
                    pointer(),
                    "The selected entity is not a meeting on this date.",
                    "Use a meeting UUID for the selected date or omit it from the group.",
                ));
            };
            if meeting.group.replace(group as u8).is_some() {
                return Err(rejected(
                    WidgetCode::DuplicateRecord,
                    pointer(),
                    "This meeting already belongs to a group.",
                    "Assign it to just one group.",
                ));
            }
        }
        legend.push(DayGroup { label: fill.label });
    }
    let meetings = meetings
        .into_iter()
        .map(|(_, meeting)| meeting)
        .collect::<Vec<_>>();
    let day = super::widget::meeting_entries(&meetings)?;
    let mut diagnostics = widget_checks::day_grouping(&day, &legend);
    for diagnostic in &mut diagnostics {
        if let Some(rest) = diagnostic.pointer.strip_prefix("/day_groups") {
            diagnostic.pointer = format!("/payload/groups{rest}");
        }
    }
    widget_checks::into_result(diagnostics)?;
    Ok(ChatDay {
        date: date.into(),
        time_zone: zone.name().into(),
        day,
        day_groups: legend,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dated_calendar_reads_resolve_one_civil_day() {
        let date = |value: &str| value.parse::<NaiveDate>().unwrap();
        let today = date("2027-01-01");
        for (message, expected) in [
            ("Покажи мне календарь за вчера", "2026-12-31"),
            ("Открой, пожалуйста, календарь на завтра", "2027-01-02"),
            ("Show my calendar for 2027-02-03.", "2027-02-03"),
        ] {
            assert_eq!(explicit_calendar_day(message, today), Some(date(expected)));
        }
        for message in [
            "Перенеси встречу в календаре на завтра",
            "Покажи календарь за сегодня и завтра",
            "Покажи календарь за вчера и перенеси встречу",
            "Покажи расписание сценариев за вчера",
        ] {
            assert_eq!(explicit_calendar_day(message, today), None);
        }
    }
}
