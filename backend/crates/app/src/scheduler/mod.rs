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
pub(crate) use plugin::next_after;

pub(crate) fn once_at_ms(at: &str) -> Result<i64> {
    Ok(chrono::DateTime::parse_from_rfc3339(at)?.timestamp_millis())
}

pub(crate) enum AuthoredStart {
    Manual,
    Recurring,
    Once { fired_at_ms: i64 },
}

pub const PLUGIN: &str = "scheduler";
const TRIGGERS: &str = "scheduler/triggers";

#[derive(Clone)]
pub struct Config {
    time_zone: Tz,
    events: BTreeMap<String, Option<Flow>>,
}

impl Config {
    pub(crate) fn time_zone(&self) -> Tz {
        self.time_zone
    }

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
    time_zone: Tz,
    events: std::collections::BTreeSet<String>,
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
        Ok(Self {
            plugin,
            routes,
            time_zone: config.time_zone,
            events: config.events.keys().cloned().collect(),
        })
    }

    pub(crate) fn event_time_zone(&self, event: &str) -> Option<Tz> {
        self.events.contains(event).then_some(self.time_zone)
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

/// Resolve an occurrence's predecessor from the trigger journal (not the
/// mutable schedule, which may already have advanced or been edited).
pub(crate) async fn previous_occurrence(
    journal: &dyn Journal,
    run: &RunId,
    event_name: &str,
) -> Result<Option<chrono::DateTime<chrono::Utc>>> {
    use cynosure_contract::types::Value;

    let Some(sequence) = run.0.strip_prefix(&format!("{TRIGGERS}:")) else {
        return Ok(None);
    };
    let sequence: u64 = sequence.parse()?;
    let stream = StreamKey {
        plugin: PLUGIN.into(),
        direction: Direction::Inbound,
    };
    let mut previous = BTreeMap::new();
    let mut cursor = 0;
    loop {
        let rows = journal.read_after(stream.clone(), cursor, 128).await?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            cursor = row.sequence;
            if let Payload::Event {
                event,
                run: None,
                value: Value::Record(fields),
            } = row.payload
                && event == event_name
            {
                let (Some(Value::Text(id)), Some(Value::Time(at))) =
                    (fields.get("schedule_id"), fields.get("scheduled_at"))
                else {
                    return Err("invalid scheduler occurrence".into());
                };
                if cursor == sequence {
                    return Ok(previous.remove(id));
                }
                previous.insert(
                    id.clone(),
                    chrono::DateTime::parse_from_rfc3339(at)?.to_utc(),
                );
            }
            if cursor >= sequence {
                return Err("missing matching scheduler occurrence".into());
            }
        }
    }
    Err("missing scheduler occurrence".into())
}

pub(crate) struct Occurrence {
    pub id: String,
    pub event: String,
    pub at: chrono::DateTime<chrono::Utc>,
    pub triggered: bool,
}

impl Installed {
    pub(crate) async fn work_schedule(
        &self,
        journal: &dyn Journal,
        zone: Tz,
        date: chrono::NaiveDate,
    ) -> Result<Vec<Occurrence>> {
        use cynosure_contract::types::Value;
        let mut rows = BTreeMap::new();
        for run in self.plugin.preview(zone, date).await? {
            rows.insert((run.at, run.id.clone()), run);
        }
        let stream = StreamKey {
            plugin: PLUGIN.into(),
            direction: Direction::Inbound,
        };
        let mut cursor = 0;
        loop {
            let batch = journal.read_after(stream.clone(), cursor, 128).await?;
            if batch.is_empty() {
                break;
            }
            for envelope in batch {
                cursor = envelope.sequence;
                if let Payload::Event {
                    event,
                    run: None,
                    value: Value::Record(fields),
                } = envelope.payload
                    && self.routes.contains_key(&event)
                    && let (Some(Value::Text(id)), Some(Value::Time(at))) =
                        (fields.get("schedule_id"), fields.get("scheduled_at"))
                {
                    let at = chrono::DateTime::parse_from_rfc3339(at)?.to_utc();
                    if at.with_timezone(&zone).date_naive() == date {
                        rows.insert(
                            (at, id.clone()),
                            Occurrence {
                                id: id.clone(),
                                event,
                                at,
                                triggered: true,
                            },
                        );
                    }
                }
            }
        }
        Ok(rows
            .into_values()
            .filter(|run| self.routes.contains_key(&run.event))
            .collect())
    }
}
