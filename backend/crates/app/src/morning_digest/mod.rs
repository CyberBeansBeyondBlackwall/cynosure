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

pub(crate) use crate::assistant_work::receipts::already_recorded;
pub(crate) use crate::assistant_work::receipts::between as completed_between;
pub use crate::assistant_work::receipts::{
    CompletedEffect, RuleProvenance, record_completed_effect,
};
pub use widget::{DigestDay, DigestGroup, DigestMeeting, DigestOverdue};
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
        titles: Default::default(),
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
            self.advance_to_presentation(host, &command.invocation().run)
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

impl Installed {
    async fn advance_to_presentation(
        &self,
        host: &UserHost,
        run: &cynosure_contract::channel::RunId,
    ) -> Result<()> {
        use cynosure_flow_executor::Status;

        // Stage the morning web command before the driver projects standalone
        // pages. Only advance the digest's own read/presentation transitions.
        let mut status = host.status(run).await?;
        loop {
            match status {
                Status::AwaitingReply { ref request }
                    if request.node == collect_registration().key => {}
                Status::Ready { ref node } if node == WIDGET => (),
                _ => return Ok(()),
            }
            let step = host.poll_run(run).await?;
            if !step.progressed {
                return Ok(());
            }
            status = step.status;
        }
    }
}

pub(crate) async fn completed_rows(
    host: &UserHost,
    run: &cynosure_contract::channel::RunId,
    scheduled_at: &str,
) -> Result<Vec<CompletedEffect>> {
    let at = chrono::DateTime::parse_from_rfc3339(scheduled_at)?.to_utc();
    let previous = scheduler::previous_occurrence(host.journal.as_ref(), run, EVENT).await?;
    completed_between(host.journal.as_ref(), previous, at).await
}
