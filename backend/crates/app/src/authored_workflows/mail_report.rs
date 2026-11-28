use std::collections::BTreeMap;

use chrono::{NaiveTime, Timelike};
use chrono_tz::Tz;
use cynosure_contract::{
    flow::{ControlEdge, ControlRoute, DataEdge, Flow, Node, PortRef, Trigger},
    plugin::NodeKey,
};

const COUNT: &str = "count";
const NOTIFY: &str = "notify";
pub(crate) const CAPABILITY: &str = "mail_statistics";
pub(crate) const NAME_PREFIX: &str = "mail-stats-";

pub(crate) fn node() -> NodeKey {
    NodeKey {
        plugin: "web".into(),
        name: CAPABILITY.into(),
    }
}

pub(crate) fn flow(time: NaiveTime, zone: Tz, titles: BTreeMap<String, String>) -> Flow {
    let plugin = |node| Node::Plugin {
        node,
        add_approval: false,
        overrides: vec![],
    };
    let port = |node: &str| PortRef {
        node: node.into(),
        port: "message".into(),
    };
    Flow {
        title: Some("Статистика по почте".into()),
        trigger: Trigger::Schedule {
            expression: format!("{} {} * * *", time.minute(), time.hour()),
            time_zone: zone.name().into(),
        },
        entry: COUNT.into(),
        nodes: [
            (COUNT.into(), plugin(node())),
            (NOTIFY.into(), plugin(crate::host::notification_node())),
        ]
        .into(),
        control_edges: [(
            "report".into(),
            ControlEdge {
                from: COUNT.into(),
                to: NOTIFY.into(),
                route: ControlRoute::Next,
            },
        )]
        .into(),
        data_edges: vec![DataEdge {
            from: port(COUNT),
            to: port(NOTIFY),
            on: None,
        }],
        titles,
    }
}

pub(crate) fn daily_time(expression: &str) -> Option<NaiveTime> {
    let [minute, hour, "*", "*", "*"] = expression.split_whitespace().collect::<Vec<_>>()[..]
    else {
        return None;
    };
    NaiveTime::from_hms_opt(hour.parse().ok()?, minute.parse().ok()?, 0)
}

pub(crate) fn supports(candidate: &Flow) -> bool {
    let Trigger::Schedule {
        expression,
        time_zone,
    } = &candidate.trigger
    else {
        return false;
    };
    let Ok(zone) = time_zone.parse() else {
        return false;
    };
    daily_time(expression).is_some_and(|time| {
        let mut expected = flow(time, zone, BTreeMap::new());
        expected.title.clone_from(&candidate.title);
        expected.titles.clone_from(&candidate.titles);
        expected == *candidate
    })
}
