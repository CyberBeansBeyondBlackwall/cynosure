use std::{
    collections::BTreeSet,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use chrono::{DateTime, SecondsFormat, Utc};
use chrono_tz::Tz;
use cynosure_base_types::{ScheduleCron as Cron, parse_schedule_cron as parse};
use cynosure_contract::{
    approval::CapabilityApproval,
    channel::NodeOutcome,
    plugin::{NodeKey, NodeRegistration, PluginRegistration},
    types::{Bindings, Ports, Type, Value},
};
use cynosure_plugin_channels::{Channels, PluginEndpoint, ReceivedCommand};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use uuid::Uuid;

use super::PLUGIN;
use crate::Result;

const BATCH: usize = 128;
const READER: &str = "scheduler/commands";

fn ports<const N: usize>(fields: [(&str, Type); N]) -> Ports {
    fields
        .into_iter()
        .map(|(key, ty)| (key.into(), ty))
        .collect()
}

fn event_type() -> Type {
    Type::Record(ports([
        ("schedule_id", Type::Text),
        ("scheduled_at", Type::Time),
    ]))
}

fn schedule_type() -> Type {
    Type::Record(ports([
        ("schedule_id", Type::Text),
        ("expression", Type::Text),
        ("event", Type::Text),
        ("time_zone", Type::Text),
        ("next_at", Type::Time),
    ]))
}

pub(super) struct Scheduler {
    db: Arc<Mutex<Connection>>,
    endpoint: Arc<PluginEndpoint>,
    time_zone: Tz,
    events: Arc<BTreeSet<String>>,
}

impl Scheduler {
    pub(super) fn register(
        path: &Path,
        channels: &mut Channels,
        time_zone: Tz,
        events: BTreeSet<String>,
    ) -> Result<Self> {
        let spec = ports([("expression", Type::Text), ("event", Type::Text)]);
        let id = ports([("schedule_id", Type::Text)]);
        let schedule = ports([("schedule", schedule_type())]);
        let nodes = [
            ("create", spec.clone(), schedule.clone()),
            (
                "change",
                spec.into_iter().chain(id.clone()).collect(),
                schedule,
            ),
            ("delete", id, Ports::new()),
            (
                "list",
                Ports::new(),
                ports([("schedules", Type::List(Box::new(schedule_type())))]),
            ),
        ]
        .into_iter()
        .map(|(name, inputs, outputs)| NodeRegistration {
            key: NodeKey {
                plugin: PLUGIN.into(),
                name: name.into(),
            },
            inputs,
            outputs,
            slot_requirements: vec![],
            approval: CapabilityApproval::NotRequired,
        })
        .collect();
        let endpoint = channels.register(
            PluginRegistration {
                plugin: PLUGIN.into(),
                nodes,
                events: events
                    .iter()
                    .map(|name| (name.clone(), event_type()))
                    .collect(),
            },
            READER,
        )?;
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "synchronous", "EXTRA")?;
        db.execute_batch(include_str!("schema.sql"))?;
        {
            let mut stmt = db.prepare("SELECT DISTINCT event FROM scheduler_schedules")?;
            for name in stmt.query_map([], |row| row.get::<_, String>(0))? {
                let name = name?;
                if !events.contains(&name) {
                    return Err(format!("scheduler event {name:?} still has schedules").into());
                }
            }
        }
        Ok(Self {
            db: Arc::new(Mutex::new(db)),
            endpoint: Arc::new(endpoint),
            time_zone,
            events: Arc::new(events),
        })
    }

    pub(super) async fn tick(&self, now: i64) -> Result<()> {
        let cursor = self.endpoint.cursor().await?;
        let commands = self.endpoint.read_after(cursor, BATCH).await?;
        let db = self.db.clone();
        let endpoint = self.endpoint.clone();
        let time_zone = self.time_zone;
        let events = self.events.clone();
        tokio::task::spawn_blocking(move || {
            let mut db = db.lock().expect("scheduler database mutex poisoned");
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // Finish due work under the old definitions before applying edits.
            if drain_due(&tx, &endpoint, now)? {
                let mut cursor = cursor;
                for cmd in commands {
                    if !endpoint.acknowledge_in(&tx, cursor, cmd.sequence())? {
                        break;
                    }
                    let outcome = execute(&tx, &cmd, &events, time_zone, now)?;
                    endpoint.reply_in(&tx, &cmd, outcome)?;
                    cursor = cmd.sequence();
                }
            }
            tx.commit()?;
            Ok(())
        })
        .await?
    }
}

fn utc(ms: i64) -> std::result::Result<DateTime<Utc>, String> {
    DateTime::from_timestamp_millis(ms).ok_or_else(|| "scheduler instant out of range".into())
}

fn time(ms: i64) -> Result<Value> {
    Ok(Value::Time(
        utc(ms)?.to_rfc3339_opts(SecondsFormat::Secs, true),
    ))
}

pub(crate) fn next_after(cron: &Cron, tz: Tz, after: i64) -> std::result::Result<i64, String> {
    let next = cron
        .find_next_occurrence(&utc(after)?.with_timezone(&tz), false)
        .map_err(|e| format!("no next cron occurrence: {e}"))?
        .timestamp_millis();
    if next <= after {
        return Err("cron did not advance past the previous instant".into());
    }
    Ok(next)
}

struct Schedule {
    id: String,
    expression: String,
    event: String,
    time_zone: String,
    next_ms: i64,
}

impl Schedule {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            expression: row.get(1)?,
            event: row.get(2)?,
            time_zone: row.get(3)?,
            next_ms: row.get(4)?,
        })
    }

    fn value(self) -> Result<Value> {
        Ok(Value::Record(Bindings::from([
            ("schedule_id".into(), Value::Text(self.id)),
            ("expression".into(), Value::Text(self.expression)),
            ("event".into(), Value::Text(self.event)),
            ("time_zone".into(), Value::Text(self.time_zone)),
            ("next_at".into(), time(self.next_ms)?),
        ])))
    }
}

fn drain_due(tx: &Transaction<'_>, endpoint: &PluginEndpoint, now: i64) -> Result<bool> {
    let mut query = tx.prepare_cached(
        "SELECT id, expression, event, time_zone, next_ms FROM scheduler_schedules
                                       WHERE next_ms <= ?1 AND NOT EXISTS (
                                         SELECT 1 FROM scheduler_retired_event r WHERE r.event=scheduler_schedules.event
                                       ) ORDER BY next_ms, id LIMIT 1",
    )?;
    for _ in 0..BATCH {
        let Some(schedule) = query.query_row([now], Schedule::from_row).optional()? else {
            return Ok(true);
        };
        let at = schedule.next_ms;
        let next = next_after(
            &parse(&schedule.expression)?,
            schedule.time_zone.parse()?,
            at,
        )?;
        endpoint.publish_event_in(
            tx,
            schedule.event,
            None,
            Value::Record(Bindings::from([
                ("schedule_id".into(), Value::Text(schedule.id.clone())),
                ("scheduled_at".into(), time(at)?),
            ])),
        )?;
        tx.execute(
            "UPDATE scheduler_schedules SET last_ms = ?1, next_ms = ?2 WHERE id = ?3",
            params![at, next, schedule.id],
        )?;
    }
    Ok(false)
}

fn execute(
    tx: &Transaction<'_>,
    command: &ReceivedCommand,
    events: &BTreeSet<String>,
    tz: Tz,
    now: i64,
) -> Result<NodeOutcome> {
    let text = |key: &str| -> &str {
        let Value::Text(text) = &command.inputs()[key] else {
            unreachable!("validated scheduler input")
        };
        text
    };
    let failed = |message| Ok(NodeOutcome::Failed { message });
    let outputs = match command.node() {
        "create" | "change" => {
            let event = text("event");
            if !events.contains(event) {
                return failed("unknown scheduler event".into());
            }
            let expression = text("expression").trim();
            let (id, after) = if command.node() == "change" {
                let id = text("schedule_id");
                let Some(last) = tx
                    .query_row(
                        "SELECT last_ms FROM scheduler_schedules WHERE id = ?1",
                        [id],
                        |row| row.get::<_, Option<i64>>(0),
                    )
                    .optional()?
                else {
                    return failed("schedule not found".into());
                };
                (id.to_owned(), last.map_or(now, |last| now.max(last)))
            } else {
                (Uuid::new_v4().to_string(), now)
            };
            let next_ms = match parse(expression).and_then(|cron| next_after(&cron, tz, after)) {
                Ok(next) => next,
                Err(message) => return failed(message),
            };
            let time_zone = tz.name();
            if command.node() == "create" {
                tx.execute("INSERT INTO scheduler_schedules (id, expression, event, time_zone, next_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![id, expression, event, time_zone, next_ms])?;
            } else {
                tx.execute("UPDATE scheduler_schedules SET expression = ?2, event = ?3, time_zone = ?4, next_ms = ?5 WHERE id = ?1",
                    params![id, expression, event, time_zone, next_ms])?;
            }
            [(
                "schedule".into(),
                Schedule {
                    id,
                    expression: expression.into(),
                    event: event.into(),
                    time_zone: time_zone.into(),
                    next_ms,
                }
                .value()?,
            )]
            .into()
        }
        "delete" => {
            if tx.execute(
                "DELETE FROM scheduler_schedules WHERE id = ?1",
                [text("schedule_id")],
            )? == 0
            {
                return failed("schedule not found".into());
            }
            Bindings::new()
        }
        "list" => {
            let mut stmt = tx.prepare_cached("SELECT id, expression, event, time_zone, next_ms FROM scheduler_schedules ORDER BY id")?;
            let values = stmt
                .query_map([], Schedule::from_row)?
                .map(|row| row?.value())
                .collect::<Result<_>>()?;
            [("schedules".into(), Value::List(values))].into()
        }
        _ => unreachable!("validated scheduler node"),
    };
    Ok(NodeOutcome::Succeeded { outputs })
}

impl Scheduler {
    pub(super) async fn preview(
        &self,
        zone: Tz,
        date: chrono::NaiveDate,
    ) -> Result<Vec<super::Occurrence>> {
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || {
            let db = db.lock().map_err(|_| "scheduler lock poisoned")?;
            let mut stmt = db.prepare(
                "SELECT id, expression, event, time_zone, next_ms FROM scheduler_schedules",
            )?;
            let mut out = vec![];
            for row in stmt.query_map([], Schedule::from_row)? {
                let schedule = row?;
                let mut at = schedule.next_ms;
                let tz = schedule.time_zone.parse()?;
                let cron = parse(&schedule.expression)?;
                // next_ms may still be due if the driver has not ticked. Leave
                // it as a plan; the inbound journal alone confirms dispatch.
                loop {
                    let instant = utc(at)?;
                    if instant.with_timezone(&zone).date_naive() != date {
                        break;
                    }
                    out.push(super::Occurrence {
                        id: schedule.id.clone(),
                        event: schedule.event.clone(),
                        at: instant,
                        triggered: false,
                    });
                    at = next_after(&cron, tz, at)?;
                }
            }
            Ok(out)
        })
        .await?
    }
}
