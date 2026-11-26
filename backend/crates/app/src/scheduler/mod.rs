//! Opt-in user schedules. Host composition, not the scheduler, chooses which
//! events launch flows and leaves unbound events available in the journal.

mod plugin;

use std::{collections::BTreeMap, path::Path};

use chrono_tz::Tz;
use cynosure_contract::{
    channel::{Direction, Payload, RunId, StreamKey},
    flow::{Flow, Trigger},
    journal::{CursorAdvance, CursorKey, Journal},
};
use cynosure_flow_executor::{Executor, Start};
use cynosure_plugin_channels::Channels;

use crate::Result;
use plugin::Scheduler;

pub const PLUGIN: &str = "scheduler";
const TRIGGERS: &str = "scheduler/triggers";

#[derive(Clone)]
pub struct Config {
    time_zone: Tz,
    events: BTreeMap<String, Option<Flow>>,
}

impl Config {
    pub(crate) fn bound_time_zone(&self, event: &str) -> Option<Tz> {
        self.events.get(event)?.as_ref()?;
        Some(self.time_zone)
    }

    /// Register named events in a configured IANA time zone. An event with a
    /// bound flow launches that flow on each occurrence; `None` just publishes.
    /// These declarations do not create any schedules.
    pub fn new(time_zone: &str, events: BTreeMap<String, Option<Flow>>) -> Result<Self> {
        let time_zone = time_zone.parse()?;
        for (name, flow) in &events {
            if name.trim().is_empty() {
                return Err("scheduler event names must not be blank".into());
            }
            if let Some(flow) = flow
                && !matches!(&flow.trigger, Trigger::PluginEvent { plugin, event } if plugin == PLUGIN && event == name)
            {
                return Err(format!("flow trigger does not match scheduler event {name:?}").into());
            }
        }
        Ok(Self { time_zone, events })
    }
}

pub(crate) struct Installed {
    plugin: Scheduler,
    routes: BTreeMap<String, Flow>,
}

impl Installed {
    pub(crate) fn register(config: &Config, path: &Path, channels: &mut Channels) -> Result<Self> {
        let plugin = Scheduler::register(
            path,
            channels,
            config.time_zone,
            config.events.keys().cloned().collect(),
        )?;
        let routes = config
            .events
            .iter()
            .filter_map(|(name, flow)| Some((name.clone(), flow.as_ref()?.clone())))
            .collect();
        Ok(Self { plugin, routes })
    }

    pub(crate) fn validate(&self, executor: &Executor) -> Result<()> {
        for flow in self.routes.values() {
            executor.validate_flow(flow.clone())?;
        }
        Ok(())
    }

    pub(crate) async fn tick(
        &self,
        executor: &Executor,
        journal: &dyn Journal,
        now: i64,
    ) -> Result<()> {
        self.plugin.tick(now).await?;
        let stream = StreamKey {
            plugin: PLUGIN.into(),
            direction: Direction::Inbound,
        };
        let key = CursorKey {
            reader: TRIGGERS.into(),
            stream: stream.clone(),
        };
        let mut cursor = journal.cursor(key.clone()).await?;
        for envelope in journal.read_after(stream, cursor, 128).await? {
            // Historical event names can outlive their host declaration. An
            // unbound event must not stop routing later events in the stream.
            let flow = match envelope.payload {
                Payload::Event {
                    event, run: None, ..
                } => self.routes.get(&event),
                _ => None,
            };
            if let Some(flow) = flow {
                // The executor atomically commits the trigger cursor and run.
                // The instance's immutable stream sequence is its durable ID.
                executor
                    .start(
                        RunId(format!("{TRIGGERS}:{}", envelope.sequence)),
                        flow.clone(),
                        Start::PluginEvent {
                            reader: TRIGGERS.into(),
                        },
                    )
                    .await?;
            } else if !journal
                .advance_cursor(CursorAdvance {
                    key: key.clone(),
                    expected: cursor,
                    through: envelope.sequence,
                })
                .await?
            {
                break;
            }
            cursor = envelope.sequence;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
