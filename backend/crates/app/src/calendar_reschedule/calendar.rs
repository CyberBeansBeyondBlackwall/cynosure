use super::{
    flow::interpretation_type,
    widget::{self, CalendarDay, CalendarItem, as_record, field, text, time},
};
use crate::{Result, UserHost, api::MessageDraft, demo_import::MOSCOW, web_ask};
use cynosure_contract::{
    approval::CapabilityApproval,
    channel::{Direction, NodeOutcome, Payload, StreamKey},
    journal::Journal,
    plugin::{NodeKey, NodeRegistration, PluginRegistration},
    slot::{SlotSelector, SlotTypeId},
    types::{Bindings, EntityId, Ports, Type, Value},
};
use cynosure_memory_store::{MemoryReader, SlotFilter};
use cynosure_plugin_channels::{Channels, PluginEndpoint, ReceivedCommand};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use time::{Date, OffsetDateTime, format_description::well_known::Rfc3339};

pub(super) fn key(name: &str) -> NodeKey {
    NodeKey {
        plugin: "calendar".into(),
        name: name.into(),
    }
}

fn ports(pairs: impl IntoIterator<Item = (&'static str, Type)>) -> Ports {
    pairs.into_iter().map(|(k, v)| (k.into(), v)).collect()
}

pub(crate) struct Installed {
    path: PathBuf,
    endpoint: PluginEndpoint,
}

impl Installed {
    pub(crate) fn register(path: &Path, channels: &mut Channels) -> Result<Self> {
        let node = |name, inputs, outputs| NodeRegistration {
            key: key(name),
            inputs,
            outputs,
            slot_requirements: vec![],
            // The local move handler enforces a durable web.ask approval of
            // the exact preview and reply; the decision input alone is insufficient.
            approval: CapabilityApproval::NotRequired,
        };
        let mail = ports([
            ("subject", Type::Text),
            ("body", Type::Text),
            ("received", Type::Time),
            ("from_email", Type::Text),
        ]);
        let endpoint = channels.register(
            PluginRegistration {
                plugin: "calendar".into(),
                events: Default::default(),
                nodes: vec![
                    node("ingest", mail.clone(), mail),
                    node(
                        "find_slot",
                        ports([
                            ("interpretation", interpretation_type()),
                            ("sender", Type::Text),
                        ]),
                        ports([
                            ("plan", widget::plan_type()),
                            ("draft", web_ask::draft_type()),
                        ]),
                    ),
                    node(
                        "move",
                        ports([
                            ("plan", widget::plan_type()),
                            ("draft", web_ask::draft_type()),
                            ("decision", web_ask::decision_type()),
                        ]),
                        ports([("message", Type::Text)]),
                    ),
                ],
            },
            "calendar/reschedule",
        )?;
        let path = path.to_owned();
        connect(&path)?.execute_batch(
            "CREATE TABLE IF NOT EXISTS calendar_local_move (
                seq INTEGER PRIMARY KEY, run TEXT NOT NULL UNIQUE, entity TEXT NOT NULL,
                source TEXT NOT NULL, old_start TEXT NOT NULL, old_end TEXT NOT NULL,
                new_start TEXT NOT NULL, new_end TEXT NOT NULL,
                simulated_to TEXT NOT NULL, simulated_text TEXT NOT NULL
            );",
        )?;
        Ok(Self { path, endpoint })
    }

    pub(crate) fn simulate_participant_move(
        &self,
        host: &UserHost,
        run: &cynosure_contract::channel::RunId,
        meeting: &EntityId,
        requested: &str,
        sender: &str,
    ) -> Result<Option<String>> {
        let reader = host.memory.reader();
        let mut db = connect(&self.path)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = tx
            .query_row(
                "SELECT simulated_text FROM calendar_local_move WHERE run=?1",
                [&run.0],
                |row| row.get(0),
            )
            .optional()?;
        if existing.is_some() {
            return Ok(existing);
        }
        let events = events(&tx, &reader)?;
        let Some(old) = events.iter().find(|event| &event.id == meeting) else {
            return Ok(None);
        };
        let Some(original) = reader.source(&old.source)? else {
            return Ok(None);
        };
        let start = parse(requested)?;
        let now = host.clock.now_ms();
        let is_future =
            |at: OffsetDateTime| at.unix_timestamp_nanos() / 1_000_000 > i128::from(now);
        if !is_future(old.start)
            || !is_future(start)
            || start.offset() != MOSCOW
            || !crate::demo_import::is_internal_participant(&original, sender)?
        {
            return Ok(None);
        }
        let Some(moved) = shifted(&events, old, start) else {
            return Ok(None);
        };
        let action = format!("Перенёс «{}» на {} (МСК)", old.title, label(moved.start)?);
        tx.execute(
            "INSERT INTO calendar_local_move (run,entity,source,old_start,old_end,new_start,new_end,simulated_to,simulated_text)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![run.0, old.id.0, old.source, wire(old.start)?, wire(old.end)?,
                wire(moved.start)?, wire(moved.end)?, sender, action],
        )?;
        tx.commit()?;
        Ok(Some(action))
    }

    pub(crate) async fn dispatch(&self, host: &UserHost) -> Result<()> {
        let mut cursor = self.endpoint.cursor().await?;
        for command in self.endpoint.read_after(cursor, 32).await? {
            let approved = if command.node() == "move" && approve(command.inputs()) {
                browser_approved(host, &command).await?
            } else {
                false
            };
            let path = self.path.clone();
            let endpoint = self.endpoint.clone();
            let reader = host.memory.reader();
            cursor = tokio::task::spawn_blocking(move || -> Result<u64> {
                let mut db = connect(&path)?;
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let outcome = match command.node() {
                    "ingest" => success(command.inputs().clone()),
                    "find_slot" => find(&tx, &reader, command.inputs())?,
                    "move" => move_meeting(&tx, &reader, &command, approved)?,
                    _ => failure("Unknown calendar command"),
                };
                // Calendar change, simulated response, command result and read
                // cursor either all commit or all replay. No external effects.
                endpoint.reply_in(&tx, &command, outcome)?;
                if !endpoint.acknowledge_in(&tx, cursor, command.sequence())? {
                    return Err("calendar dispatcher lost its cursor".into());
                }
                tx.commit()?;
                Ok(command.sequence())
            })
            .await??;
        }
        Ok(())
    }
}

fn connect(path: &Path) -> Result<Connection> {
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(5))?;
    Ok(db)
}

fn approve(inputs: &Bindings) -> bool {
    matches!(inputs.get("decision"), Some(Value::Sum { variant, payload: None }) if variant == "approve")
}

async fn browser_approved(host: &UserHost, command: &ReceivedCommand) -> Result<bool> {
    let mut after = 0;
    let mut reviewed = None;
    loop {
        let rows = host.web.read_after(after, 128).await?;
        if rows.is_empty() {
            break;
        }
        for ask in rows {
            after = ask.sequence();
            if ask.node() == widget::ASK && ask.invocation().run == command.invocation().run {
                if reviewed.is_some()
                    || ["plan", "draft"]
                        .iter()
                        .any(|k| ask.inputs().get(*k) != command.inputs().get(*k))
                {
                    return Ok(false);
                }
                reviewed = Some(ask.invocation().clone());
            }
        }
    }
    let Some(reviewed) = reviewed else {
        return Ok(false);
    };
    let stream = StreamKey {
        plugin: "web".into(),
        direction: Direction::Inbound,
    };
    let mut after = 0;
    loop {
        let rows = host.journal.read_after(stream.clone(), after, 128).await?;
        if rows.is_empty() {
            return Ok(false);
        }
        for row in rows {
            after = row.sequence;
            if let Payload::Result {
                invocation,
                outcome,
            } = row.payload
                && invocation == reviewed
            {
                return Ok(
                    matches!(outcome, NodeOutcome::Succeeded { outputs } if approve(&outputs)),
                );
            }
        }
    }
}

fn success(outputs: Bindings) -> NodeOutcome {
    NodeOutcome::Succeeded { outputs }
}
fn failure(message: &str) -> NodeOutcome {
    NodeOutcome::Failed {
        message: message.into(),
    }
}
fn message(text: String) -> NodeOutcome {
    success([("message".into(), Value::Text(text))].into())
}
fn parse(value: &str) -> Result<OffsetDateTime> {
    Ok(OffsetDateTime::parse(value, &Rfc3339)?)
}
fn wire(at: OffsetDateTime) -> Result<String> {
    Ok(at.format(&Rfc3339)?)
}

#[derive(Clone)]
struct Event {
    id: EntityId,
    source: String,
    title: String,
    start: OffsetDateTime,
    end: OffsetDateTime,
}

fn events(db: &Transaction<'_>, reader: &MemoryReader) -> Result<Vec<Event>> {
    let selector = SlotSelector {
        type_id: SlotTypeId("Meeting".into()),
        name: Some("meeting".try_into()?),
    };
    let filter = SlotFilter {
        selector,
        value: None,
    };
    let mut events = Vec::new();
    let mut after = None;
    let mut last_move = db.prepare("SELECT new_start, new_end FROM calendar_local_move WHERE entity=?1 ORDER BY seq DESC LIMIT 1")?;
    loop {
        let ids = reader.find_slots(std::slice::from_ref(&filter), after.as_ref(), 128)?;
        if ids.is_empty() {
            break;
        }
        after = ids.last().cloned();
        for id in ids {
            let Some(entity) = reader.slot_entity(&id)? else {
                continue;
            };
            for (name, slot) in &entity.slots {
                if name.as_str() != "meeting" {
                    continue;
                }
                if slot.slot.type_id != filter.selector.type_id
                    || !slot.source.starts_with("demo:calendar.ics:")
                {
                    continue;
                }
                let fields = as_record(&slot.slot.value)?;
                let mut schedule = last_move.query([&id.0])?;
                let (start, end) = if let Some(row) = schedule.next()? {
                    (
                        parse(&row.get::<_, String>(0)?)?,
                        parse(&row.get::<_, String>(1)?)?,
                    )
                } else {
                    (parse(time(fields, "start")?)?, parse(time(fields, "end")?)?)
                };
                events.push(Event {
                    id: id.clone(),
                    source: slot.source.clone(),
                    title: text(fields, "summary")?.into(),
                    start: start.to_offset(MOSCOW),
                    end: end.to_offset(MOSCOW),
                });
            }
        }
    }
    events.sort_by(|a, b| (a.start, &a.id).cmp(&(b.start, &b.id)));
    Ok(events)
}

fn words(raw: &str) -> Vec<String> {
    raw.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn matching<'a>(events: &'a [Event], topic: &str, date: Date) -> Option<&'a Event> {
    let query = words(topic);
    if query.is_empty() {
        return None;
    }
    let mut matches = events.iter().filter(|event| {
        event.start.date() == date
            && words(&event.title)
                .windows(query.len())
                .any(|window| window == query)
    });
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

fn shifted(events: &[Event], old: &Event, start: OffsetDateTime) -> Option<Event> {
    let end = start.checked_add(old.end - old.start)?;
    if old.start == start
        || events
            .iter()
            .any(|e| e.id != old.id && e.start < end && start < e.end)
    {
        return None;
    }
    Some(Event {
        start,
        end,
        ..old.clone()
    })
}

fn plan(events: &[Event], old: &Event, moved: &Event) -> Result<Value> {
    let day_items = |date: Date, after: bool| -> Result<Vec<CalendarItem>> {
        let mut items = Vec::new();
        for event in events {
            let changed = event.id == old.id;
            let event = if after && changed { moved } else { event };
            if event.start.date() <= date
                && (event.end.date() > date
                    || event.end.date() == date && event.end.time() != time::Time::MIDNIGHT)
            {
                items.push(CalendarItem {
                    title: event.title.clone(),
                    start: wire(event.start)?,
                    end: wire(event.end)?,
                    changed,
                });
            }
        }
        items.sort_by(|a, b| (&a.start, &a.title).cmp(&(&b.start, &b.title)));
        Ok(items)
    };
    let mut dates = vec![old.start.date(), moved.start.date()];
    dates.dedup();
    let days = dates
        .into_iter()
        .map(|date| {
            Ok(CalendarDay {
                date: date.to_string(),
                before: day_items(date, false)?,
                after: day_items(date, true)?,
            })
        })
        .collect::<Result<_>>()?;
    Ok(Value::Record(
        [
            ("entity".into(), Value::EntityRef(old.id.clone())),
            ("old_start".into(), Value::Time(wire(old.start)?)),
            ("new_start".into(), Value::Time(wire(moved.start)?)),
            ("days".into(), widget::days_value(days)),
        ]
        .into(),
    ))
}

fn label(at: OffsetDateTime) -> Result<String> {
    Ok(at.format(time::macros::format_description!(
        "[day].[month].[year] в [hour]:[minute]"
    ))?)
}

fn find(db: &Transaction<'_>, reader: &MemoryReader, inputs: &Bindings) -> Result<NodeOutcome> {
    let parsed = as_record(field(inputs, "interpretation")?)?;
    let original = parse(time(parsed, "original_day")?)?;
    let start = parse(time(parsed, "new_start")?)?;
    if original.offset() != MOSCOW
        || start.offset() != MOSCOW
        || original.time() != time::Time::MIDNIGHT
    {
        return Ok(failure(
            "The interpreted time is not in the imported calendar zone",
        ));
    }
    let events = events(db, reader)?;
    let Some(old) = matching(&events, text(parsed, "topic")?, original.date()) else {
        return Ok(failure(
            "No unique meeting matches the requested topic and original date",
        ));
    };
    let Some(moved) = shifted(&events, old, start) else {
        return Ok(failure(
            "The requested slot is not free in the leader's calendar or is unchanged",
        ));
    };
    let draft = MessageDraft {
        recipient: text(inputs, "sender")?.into(),
        text: format!(
            "Встреча «{}» перенесена на {} (МСК). Занятость других участников не проверялась.",
            old.title,
            label(moved.start)?
        ),
    };
    Ok(success(
        [
            ("plan".into(), plan(&events, old, &moved)?),
            ("draft".into(), web_ask::draft_value(draft)),
        ]
        .into(),
    ))
}

fn move_meeting(
    db: &Transaction<'_>,
    reader: &MemoryReader,
    command: &ReceivedCommand,
    approved: bool,
) -> Result<NodeOutcome> {
    let inputs = command.inputs();
    if !approve(inputs) {
        return Ok(message(
            "Перенос не одобрен. Календарь не изменён, ответ не отправлен.".into(),
        ));
    }
    if !approved {
        return Ok(failure(
            "No matching browser approval for this calendar move",
        ));
    }
    let frozen = field(inputs, "plan")?;
    let fields = as_record(frozen)?;
    let events = events(db, reader)?;
    let Some(old) = events
        .iter()
        .find(|e| fields.get("entity") == Some(&Value::EntityRef(e.id.clone())))
    else {
        return Ok(failure("The meeting is no longer in the imported calendar"));
    };
    let Some(moved) = shifted(&events, old, parse(time(fields, "new_start")?)?) else {
        return Ok(failure("The approved slot is no longer available"));
    };
    if &plan(&events, old, &moved)? != frozen {
        return Ok(failure(
            "The approved preview is stale; the calendar was not changed",
        ));
    }
    let draft = web_ask::draft(inputs)?;
    let inserted = db.execute(
        "INSERT INTO calendar_local_move (run,entity,source,old_start,old_end,new_start,new_end,simulated_to,simulated_text)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9) ON CONFLICT(run) DO NOTHING",
        params![command.invocation().run.0,old.id.0,old.source,wire(old.start)?,wire(old.end)?,wire(moved.start)?,wire(moved.end)?,draft.recipient,draft.text],
    )?;
    if inserted != 1 {
        return Ok(failure("A move has already been recorded for this run"));
    }
    Ok(message(format!(
        "«{}»: {} → {} (МСК). Перенос записан в локальную историю. Ответ только имитирован.",
        old.title,
        label(old.start)?,
        label(moved.start)?
    )))
}
