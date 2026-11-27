use cynosure_contract::{
    approval::CapabilityApproval,
    plugin::{NodeKey, NodeRegistration},
    types::{Type, Value},
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{Result, UserHost};

pub(crate) const WIDGET: &str = "morning_digest";

// Define the browser fields and the executor wire schema together. A timestamp
// uses a checked Time on the flow wire and an RFC3339 string in the browser.
macro_rules! record {
    ($name:ident { $($field:ident: $kind:ident $(($nested:ident))?),* $(,)? }) => {
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
        pub struct $name { $(pub $field: record!(@rust $kind $(($nested))?)),* }
        impl $name {
            fn schema() -> Type {
                Type::Record([ $((stringify!($field).into(), record!(@type $kind $(($nested))?))),* ].into())
            }
            fn encode(self) -> Value {
                Value::Record([ $((stringify!($field).into(), record!(@encode self.$field, $kind $(($nested))?))),* ].into())
            }
            pub(crate) fn decode(value: &Value) -> Result<Self> {
                let Value::Record(fields) = value else { return Err("invalid digest record".into()); };
                Ok(Self { $($field: record!(@decode fields.get(stringify!($field)), $kind $(($nested))?) ),* })
            }
        }
    };
    (@rust Text) => { String };
    (@rust Time) => { String };
    (@rust Number) => { u32 };
    (@rust Index) => { Option<u8> };
    (@rust List($nested:ident)) => { Vec<$nested> };
    (@type List($nested:ident)) => { Type::List(Box::new($nested::schema())) };
    (@type Index) => { Type::Optional(Box::new(Type::Number)) };
    (@type $kind:ident) => { Type::$kind };
    (@encode $v:expr, List($nested:ident)) => { Value::List($v.into_iter().map($nested::encode).collect()) };
    (@encode $v:expr, Number) => { Value::Number($v.into()) };
    (@encode $v:expr, Index) => { Value::Optional($v.map(|n| Box::new(Value::Number(n.into())))) };
    (@encode $v:expr, $kind:ident) => { Value::$kind($v) };
    // Lists and indexes were added later; older recorded commands omit them.
    (@decode $v:expr, List($nested:ident)) => { match $v {
        None => vec![],
        Some(Value::List(items)) => items.iter().map($nested::decode).collect::<Result<Vec<_>>>()?,
        _ => return Err("invalid digest list".into()),
    } };
    (@decode $v:expr, Index) => { match $v {
        None | Some(Value::Optional(None)) => None,
        Some(Value::Optional(Some(value))) => match value.as_ref() {
            Value::Number(n) => Some(n.as_u64().and_then(|n| n.try_into().ok()).ok_or("invalid digest group")?),
            _ => return Err("invalid digest group".into()),
        },
        _ => return Err("invalid digest group".into()),
    } };
    (@decode $v:expr, Number) => { match $v.ok_or("missing digest field")? {
        Value::Number(value) => value.as_u64().and_then(|n| n.try_into().ok()).ok_or("invalid digest count")?,
        _ => return Err("invalid digest number".into()),
    } };
    (@decode $v:expr, $kind:ident) => { match $v.ok_or("missing digest field")? {
        Value::$kind(value) => value.clone(),
        _ => return Err("invalid digest field".into()),
    } };
}

record!(DigestMeeting {
    title: Text,
    start: Time,
    end: Time,
    group: Index
});
// The agent's legend for `DigestMeeting::group`, such as «нужны вы».
record!(DigestGroup { label: Text });
record!(DigestOverdue {
    entity: Text,
    title: Text,
    due: Time
});
record!(DigestDay {
    date: Text,
    time_zone: Text,
    scheduled_at: Time,
    meetings: List(DigestMeeting),
    overdue: List(DigestOverdue),
    meetings_since_yesterday: Number,
    mail_since_yesterday: Number,
    groups: List(DigestGroup),
});

pub(super) fn day_type() -> Type {
    DigestDay::schema()
}
pub(super) fn encode(day: DigestDay) -> Value {
    day.encode()
}

pub(crate) fn widget_registration() -> NodeRegistration {
    NodeRegistration {
        key: NodeKey {
            plugin: "web".into(),
            name: WIDGET.into(),
        },
        inputs: [
            ("day".into(), day_type()),
            ("summary".into(), super::compose::filling_type()),
        ]
        .into(),
        outputs: Default::default(),
        slot_requirements: vec![],
        approval: CapabilityApproval::NotRequired,
    }
}

/// The agent's filling of a morning command; older commands have none.
pub(crate) fn summary_of(
    inputs: &cynosure_contract::types::Bindings,
) -> Result<Option<super::Filling>> {
    inputs
        .get("summary")
        .map(super::Filling::decode)
        .transpose()
}

/// Put the agent's Day grouping on the collected meetings.
pub(crate) fn apply(day: &mut DigestDay, filling: &super::Filling) -> Result<()> {
    day.groups = filling
        .groups
        .iter()
        .map(|label| DigestGroup {
            label: label.clone(),
        })
        .collect();
    for pick in &filling.meetings {
        let meeting = usize::try_from(pick.index)
            .ok()
            .and_then(|i| day.meetings.get_mut(i))
            .ok_or("summary names a meeting the day does not have")?;
        meeting.group = Some(u8::try_from(pick.group)?);
    }
    Ok(())
}

pub(crate) async fn latest(host: &UserHost) -> Result<Option<DigestDay>> {
    let mut cursor = 0;
    let mut latest = None;
    loop {
        let commands = host.web.read_after(cursor, 128).await?;
        if commands.is_empty() {
            return Ok(latest);
        }
        for command in commands {
            cursor = command.sequence();
            if command.node() == WIDGET {
                let mut day =
                    DigestDay::decode(command.inputs().get("day").ok_or("missing digest day")?)?;
                if let Some(filling) = summary_of(command.inputs())? {
                    apply(&mut day, &filling)?;
                }
                let at = chrono::DateTime::parse_from_rfc3339(&day.scheduled_at)?;
                // A replayed older occurrence cannot replace a newer day.
                if latest.as_ref().is_none_or(|previous: &DigestDay| {
                    previous
                        .scheduled_at
                        .parse::<chrono::DateTime<chrono::FixedOffset>>()
                        .is_ok_and(|prev| prev <= at)
                }) {
                    latest = Some(day);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(groups: Vec<&str>, meeting_groups: &[Option<u8>]) -> DigestDay {
        DigestDay {
            date: "2026-12-10".into(),
            time_zone: "UTC".into(),
            scheduled_at: "2026-12-10T08:30:00Z".into(),
            meetings: meeting_groups
                .iter()
                .enumerate()
                .map(|(i, group)| DigestMeeting {
                    title: format!("Встреча {i}"),
                    start: format!("2026-12-10T1{i}:00:00+00:00"),
                    end: format!("2026-12-10T1{i}:30:00+00:00"),
                    group: *group,
                })
                .collect(),
            overdue: vec![],
            meetings_since_yesterday: 0,
            mail_since_yesterday: 0,
            groups: groups
                .into_iter()
                .map(|label| DigestGroup {
                    label: label.into(),
                })
                .collect(),
        }
    }

    #[test]
    fn groups_round_trip_and_older_records_decode_ungrouped() {
        let grouped = day(vec!["нужны вы", "по желанию"], &[Some(0), None, Some(1)]);
        assert_eq!(
            DigestDay::decode(&encode(grouped.clone())).unwrap(),
            grouped
        );

        let Value::Record(mut fields) = encode(grouped) else {
            unreachable!()
        };
        fields.remove("groups");
        let Some(Value::List(meetings)) = fields.get_mut("meetings") else {
            unreachable!()
        };
        for meeting in meetings {
            let Value::Record(meeting) = meeting else {
                unreachable!()
            };
            meeting.remove("group");
        }
        let old = DigestDay::decode(&Value::Record(fields)).unwrap();
        assert!(old.groups.is_empty());
        assert!(old.meetings.iter().all(|m| m.group.is_none()));
    }

    #[test]
    fn day_widget_rejects_a_legend_it_cannot_show() {
        use crate::chat::widget::day_entries;
        let (entries, groups) = day_entries(&day(vec!["нужны вы"], &[Some(0), None])).unwrap();
        assert_eq!(groups.len(), 1);
        assert!(matches!(
            &entries[0],
            cynosure_contract::chat::DayEntry::Meeting { group: Some(0), .. }
        ));
        let five = vec!["a", "b", "c", "d", "e"];
        assert!(day_entries(&day(five, &[])).is_err());
        assert!(day_entries(&day(vec![" "], &[])).is_err());
        assert!(day_entries(&day(vec!["нужны вы"], &[Some(1)])).is_err());
    }
}
