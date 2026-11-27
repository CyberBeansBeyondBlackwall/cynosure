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
                Ok(Self { $($field: record!(@decode fields.get(stringify!($field)).ok_or("missing digest field")?, $kind $(($nested))?) ),* })
            }
        }
    };
    (@rust Text) => { String };
    (@rust Time) => { String };
    (@rust Number) => { u32 };
    (@rust List($nested:ident)) => { Vec<$nested> };
    (@type List($nested:ident)) => { Type::List(Box::new($nested::schema())) };
    (@type $kind:ident) => { Type::$kind };
    (@encode $v:expr, List($nested:ident)) => { Value::List($v.into_iter().map($nested::encode).collect()) };
    (@encode $v:expr, Number) => { Value::Number($v.into()) };
    (@encode $v:expr, $kind:ident) => { Value::$kind($v) };
    (@decode $v:expr, List($nested:ident)) => { match $v {
        Value::List(items) => items.iter().map($nested::decode).collect::<Result<Vec<_>>>()?,
        _ => return Err("invalid digest list".into()),
    } };
    (@decode $v:expr, Number) => { match $v {
        Value::Number(value) => value.as_u64().and_then(|n| n.try_into().ok()).ok_or("invalid digest count")?,
        _ => return Err("invalid digest number".into()),
    } };
    (@decode $v:expr, $kind:ident) => { match $v {
        Value::$kind(value) => value.clone(),
        _ => return Err("invalid digest field".into()),
    } };
}

record!(DigestMeeting {
    title: Text,
    start: Time,
    end: Time
});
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
        inputs: [("day".into(), day_type())].into(),
        outputs: Default::default(),
        slot_requirements: vec![],
        approval: CapabilityApproval::NotRequired,
    }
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
                let day =
                    DigestDay::decode(command.inputs().get("day").ok_or("missing digest day")?)?;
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
