//! Opt-in morning digest. The scheduler owns cadence; a collector reads the
//! candidates, the agent step selects, and the web widget publishes.
mod collect;
pub(crate) use collect::meetings_overlapping;
pub(crate) use collect::midnight as local_midnight;
pub mod compose;
pub mod investigate;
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
pub(crate) use compose::{COMPOSE, Compose, ComposeState};
pub use compose::{Candidates, Filling, MorningUsage, StubModel};
pub use widget::{DigestDay, DigestGroup, DigestMeeting, DigestOverdue};
pub(crate) use widget::{WIDGET, apply, latest, summary_of, widget_registration};

pub const EVENT: &str = "morning-digest";
const COLLECT: &str = "collect";

#[cfg(unix)]
pub(crate) fn trial_stubs() -> std::collections::HashMap<NodeKey, crate::workflow_try::Simulation> {
    use crate::workflow_try::{Simulated, Simulation};
    [
        (
            collect_registration().key,
            (|_| {
                Simulated::Reply(
                    [
                        ("candidates".into(), Candidates::default().encode()),
                        (
                            "day".into(),
                            widget::encode(DigestDay {
                                date: "2026-12-10".into(),
                                time_zone: "Europe/Moscow".into(),
                                scheduled_at: "2026-12-10T05:00:00Z".into(),
                                meetings: vec![],
                                overdue: vec![],
                                meetings_since_yesterday: 0,
                                mail_since_yesterday: 0,
                                groups: vec![],
                            }),
                        ),
                    ]
                    .into(),
                )
            }) as Simulation,
        ),
        (
            widget_registration().key,
            (|_| Simulated::Reply(Default::default())) as Simulation,
        ),
    ]
    .into()
}

#[cfg(unix)]
pub(crate) fn simulate_compose(
    request: &cynosure_contract::think::ThinkRequest,
) -> Option<Result<Value>> {
    compose::is_compose(&request.spec)
        .then(|| Ok(StubModel::fill(&Candidates::decode(&request.inputs)?).encode()))
}

pub(crate) fn collect_registration() -> NodeRegistration {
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
        outputs: [
            ("day".into(), widget::day_type()),
            ("candidates".into(), Type::Text),
        ]
        .into(),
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
        title: None,
        trigger: Trigger::PluginEvent {
            plugin: scheduler::PLUGIN.into(),
            event: EVENT.into(),
        },
        entry: COLLECT.into(),
        nodes: [
            (COLLECT.into(), plugin(collect_registration().key)),
            (
                COMPOSE.into(),
                Node::Think {
                    spec: compose::spec(),
                },
            ),
            (WIDGET.into(), plugin(widget_registration().key)),
        ]
        .into(),
        control_edges: [
            (
                "compose".into(),
                ControlEdge {
                    from: COLLECT.into(),
                    to: COMPOSE.into(),
                    route: ControlRoute::Next,
                },
            ),
            (
                "present".into(),
                ControlEdge {
                    from: COMPOSE.into(),
                    to: WIDGET.into(),
                    route: ControlRoute::Next,
                },
            ),
        ]
        .into(),
        data_edges: [
            ((COLLECT, "day"), (WIDGET, "day")),
            ((COLLECT, "candidates"), (COMPOSE, "candidates")),
            ((COMPOSE, "result"), (WIDGET, "summary")),
        ]
        .into_iter()
        .map(|((from, out), (to, input))| DataEdge {
            from: PortRef {
                node: from.into(),
                port: out.into(),
            },
            to: PortRef {
                node: to.into(),
                port: input.into(),
            },
            on: None,
        })
        .collect(),
        titles: [
            (COLLECT.into(), "Собираю письма, задачи и встречи".into()),
            (COMPOSE.into(), "Выбираю главное".into()),
            (WIDGET.into(), "Присылаю сводку".into()),
        ]
        .into(),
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
            let zone = host
                .authored_schedule_zone(&command.invocation().run)?
                .unwrap_or(self.zone);
            let day =
                tokio::task::spawn_blocking(move || collect::day(&reader, at, zone)).await??;
            let mut day = day;
            day.mail_since_yesterday = collect::mail_count(host.journal.as_ref(), at, zone).await?;
            let candidates = collect::candidates(host, &day, at, zone).await?;
            self.endpoint
                .reply(
                    &command,
                    NodeOutcome::Succeeded {
                        outputs: [
                            ("day".into(), widget::encode(day)),
                            ("candidates".into(), candidates.encode()),
                        ]
                        .into(),
                    },
                )
                .await?;
            host.compose.composing(&command.invocation().run, true);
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
        // pages. Only advance the digest's own read, agent and presentation
        // transitions.
        let mut status = host.status(run).await?;
        loop {
            let composing = match status {
                Status::AwaitingReply { ref request }
                    if request.node == collect_registration().key =>
                {
                    false
                }
                Status::Ready { ref node } => match host.executor.run_node(run, node).await? {
                    Some(Node::Think { spec }) if compose::is_compose(&spec) => true,
                    Some(Node::Plugin { node, .. }) if node == widget_registration().key => false,
                    _ => {
                        host.compose.composing(run, false);
                        return Ok(());
                    }
                },
                _ => {
                    host.compose.composing(run, false);
                    return Ok(());
                }
            };
            let step = match host.poll_run(run).await {
                Err(err) if composing => {
                    // The driver retries the agent step after its recorded backoff.
                    eprintln!("morning summary {}: {err}", run.0);
                    return Ok(());
                }
                result => result?,
            };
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
    let previous = if run.0.starts_with("scheduler/triggers:") {
        scheduler::previous_occurrence(host.journal.as_ref(), run, EVENT).await?
    } else if let Some(version) = host.authored_run_version(run).await? {
        host.chat
            .previous_scenario_occurrence(&version.name, at.timestamp_millis())?
    } else {
        None
    };
    completed_between(host.journal.as_ref(), previous, at).await
}

/// Tell the user once per morning that its summary is late. The summary
/// itself follows when a retry of the agent step passes the checks.
pub(crate) fn announce_delays(host: &UserHost) -> Result<()> {
    for run in host.compose.unnotified() {
        let key = format!("morning-delay/{}", run.0);
        host.chat.publish(
            &key,
            host.clock.now_ms(),
            cynosure_contract::chat::ChatBody::Service {
                text: cynosure_contract::chat::plain(DELAY_NOTICE),
            },
            None,
            &[],
        )?;
        host.compose.mark_notified(&run);
    }
    Ok(())
}

pub const DELAY_NOTICE: &str =
    "Внутренняя ошибка: утренняя сводка придёт, как только её удастся собрать.";
