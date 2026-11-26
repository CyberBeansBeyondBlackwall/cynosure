use crate::{Result, web_ask};
use cynosure_contract::{
    approval::CapabilityApproval,
    plugin::{NodeKey, NodeRegistration},
    types::{Bindings, Type, Value},
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

pub(crate) const ASK: &str = "ask_calendar";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct CalendarPreview {
    pub days: Vec<CalendarDay>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct CalendarDay {
    pub date: String,
    pub before: Vec<CalendarItem>,
    pub after: Vec<CalendarItem>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct CalendarItem {
    pub title: String,
    pub start: String,
    pub end: String,
    pub changed: bool,
}

fn record<const N: usize>(fields: [(&str, Type); N]) -> Type {
    Type::Record(fields.map(|(k, v)| (k.into(), v)).into())
}
fn list(ty: Type) -> Type {
    Type::List(Box::new(ty))
}

pub(super) fn plan_type() -> Type {
    let items = list(record([
        ("title", Type::Text),
        ("start", Type::Time),
        ("end", Type::Time),
        ("changed", Type::Bool),
    ]));
    record([
        ("entity", Type::EntityRef),
        ("old_start", Type::Time),
        ("new_start", Type::Time),
        (
            "days",
            list(record([
                ("date", Type::Text),
                ("before", items.clone()),
                ("after", items),
            ])),
        ),
    ])
}

pub(crate) fn ask_registration() -> NodeRegistration {
    NodeRegistration {
        key: NodeKey {
            plugin: "web".into(),
            name: ASK.into(),
        },
        inputs: [
            ("draft".into(), web_ask::draft_type()),
            ("plan".into(), plan_type()),
        ]
        .into(),
        outputs: [("decision".into(), web_ask::decision_type())].into(),
        slot_requirements: vec![],
        approval: CapabilityApproval::NotRequired,
    }
}

fn value<const N: usize>(pairs: [(&str, Value); N]) -> Value {
    Value::Record(pairs.map(|(k, v)| (k.into(), v)).into())
}

pub(super) fn days_value(days: Vec<CalendarDay>) -> Value {
    let items = |all: Vec<CalendarItem>| {
        Value::List(
            all.into_iter()
                .map(|item| {
                    value([
                        ("title", Value::Text(item.title)),
                        ("start", Value::Time(item.start)),
                        ("end", Value::Time(item.end)),
                        ("changed", Value::Bool(item.changed)),
                    ])
                })
                .collect(),
        )
    };
    Value::List(
        days.into_iter()
            .map(|day| {
                value([
                    ("date", Value::Text(day.date)),
                    ("before", items(day.before)),
                    ("after", items(day.after)),
                ])
            })
            .collect(),
    )
}

pub(super) fn as_record(value: &Value) -> Result<&Bindings> {
    match value {
        Value::Record(fields) => Ok(fields),
        _ => Err("expected calendar record".into()),
    }
}
pub(super) fn field<'a>(fields: &'a Bindings, key: &str) -> Result<&'a Value> {
    fields
        .get(key)
        .ok_or_else(|| "missing calendar field".into())
}
pub(super) fn text<'a>(fields: &'a Bindings, key: &str) -> Result<&'a str> {
    match field(fields, key)? {
        Value::Text(text) => Ok(text),
        _ => Err("expected calendar text".into()),
    }
}
pub(super) fn time<'a>(fields: &'a Bindings, key: &str) -> Result<&'a str> {
    match field(fields, key)? {
        Value::Time(time) => Ok(time),
        _ => Err("expected calendar timestamp".into()),
    }
}
fn as_list(value: &Value) -> Result<&[Value]> {
    match value {
        Value::List(values) => Ok(values),
        _ => Err("expected calendar list".into()),
    }
}

pub(crate) fn preview(inputs: &Bindings) -> Result<CalendarPreview> {
    let plan = as_record(field(inputs, "plan")?)?;
    let items = |values| -> Result<Vec<_>> {
        as_list(values)?
            .iter()
            .map(|item| {
                let item = as_record(item)?;
                Ok(CalendarItem {
                    title: text(item, "title")?.into(),
                    start: time(item, "start")?.into(),
                    end: time(item, "end")?.into(),
                    changed: field(item, "changed")? == &Value::Bool(true),
                })
            })
            .collect()
    };
    let days = as_list(field(plan, "days")?)?
        .iter()
        .map(|day| {
            let day = as_record(day)?;
            Ok(CalendarDay {
                date: text(day, "date")?.into(),
                before: items(field(day, "before")?)?,
                after: items(field(day, "after")?)?,
            })
        })
        .collect::<Result<_>>()?;
    Ok(CalendarPreview { days })
}
