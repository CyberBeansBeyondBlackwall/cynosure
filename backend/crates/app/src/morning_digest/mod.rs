//! Opt-in, deterministic morning digest. The scheduler owns cadence.
mod collect;
mod widget;

use chrono_tz::Tz;
use cynosure_contract::{
    approval::CapabilityApproval,
    channel::NodeOutcome,
    flow::{ControlEdge, ControlRoute, DataEdge, Flow, Node, PortRef, Trigger},
    plugin::{NodeKey, NodeRegistration, PluginRegistration},
    types::{Type, Value},
};
use cynosure_plugin_channels::{Channels, PluginEndpoint};

use crate::{Result, UserHost, scheduler};

pub use widget::{DigestDay, DigestMeeting, DigestOverdue};
pub(crate) use widget::{WIDGET, latest, widget_registration};

pub const EVENT: &str = "morning-digest";
const COLLECT: &str = "collect";

fn collect_registration() -> NodeRegistration {
    NodeRegistration {
        key: NodeKey {
            plugin: EVENT.into(),
            name: COLLECT.into(),
        },
        inputs: [(
            "event".into(),
            Type::Record(
                [
                    ("schedule_id".into(), Type::Text),
                    ("scheduled_at".into(), Type::Time),
                ]
                .into(),
            ),
        )]
        .into(),
        outputs: [("day".into(), widget::day_type())].into(),
        slot_requirements: vec![],
        approval: CapabilityApproval::NotRequired,
    }
}

/// Bind this flow to [`EVENT`] in the user's scheduler configuration. Creating
/// the binding does not create or edit a schedule.
pub fn flow() -> Flow {
    let plugin = |key| Node::Plugin {
        node: key,
        add_approval: false,
        overrides: vec![],
    };
    Flow {
        trigger: Trigger::PluginEvent {
            plugin: scheduler::PLUGIN.into(),
            event: EVENT.into(),
        },
        entry: COLLECT.into(),
        nodes: [
            (COLLECT.into(), plugin(collect_registration().key)),
            (WIDGET.into(), plugin(widget_registration().key)),
        ]
        .into(),
        control_edges: [(
            "present".into(),
            ControlEdge {
                from: COLLECT.into(),
                to: WIDGET.into(),
                route: ControlRoute::Next,
            },
        )]
        .into(),
        data_edges: vec![DataEdge {
            from: PortRef {
                node: COLLECT.into(),
                port: "day".into(),
            },
            to: PortRef {
                node: WIDGET.into(),
                port: "day".into(),
            },
            on: None,
        }],
    }
}

pub(crate) struct Installed {
    endpoint: PluginEndpoint,
    zone: Tz,
}

impl Installed {
    pub(crate) fn register(zone: Tz, channels: &mut Channels) -> Result<Self> {
        let endpoint = channels.register(
            PluginRegistration {
                plugin: EVENT.into(),
                nodes: vec![collect_registration()],
                events: Default::default(),
            },
            "morning-digest/dispatch",
        )?;
        Ok(Self { endpoint, zone })
    }

    pub(crate) async fn dispatch(&self, host: &UserHost) -> Result<()> {
        let mut cursor = self.endpoint.cursor().await?;
        for command in self.endpoint.read_after(cursor, 32).await? {
            let Some(Value::Record(event)) = command.inputs().get("event") else {
                return Err("missing digest schedule event".into());
            };
            let at = collect::timestamp(event, "scheduled_at")?;
            let reader = host.memory.reader();
            let zone = self.zone;
            let day =
                tokio::task::spawn_blocking(move || collect::day(&reader, at, zone)).await??;
            let mut day = day;
            day.mail_since_yesterday = collect::mail_count(host.journal.as_ref(), at, zone).await?;
            self.endpoint
                .reply(
                    &command,
                    NodeOutcome::Succeeded {
                        outputs: [("day".into(), widget::encode(day))].into(),
                    },
                )
                .await?;
            if !self
                .endpoint
                .acknowledge(cursor, command.sequence())
                .await?
            {
                break;
            }
            cursor = command.sequence();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
