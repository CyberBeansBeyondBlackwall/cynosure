use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use chrono_tz::{GapInfo, Tz};
use cynosure_contract::{
    channel::{Direction, Payload, StreamKey},
    journal::Journal,
    slot::SlotSelector,
    types::{Bindings, Value},
};
use cynosure_memory_store::{MemoryReader, SlotFilter, SlotLookup};

use super::{DigestDay, DigestMeeting, DigestOverdue};
use crate::{Result, mail};

pub(super) fn timestamp(fields: &Bindings, key: &str) -> Result<DateTime<Utc>> {
    let Some(Value::Time(at)) = fields.get(key) else {
        return Err("missing digest timestamp".into());
    };
    Ok(DateTime::parse_from_rfc3339(at)?.to_utc())
}

pub(super) fn midnight(zone: Tz, date: NaiveDate) -> Result<DateTime<Utc>> {
    let local = date.and_hms_opt(0, 0, 0).ok_or("invalid digest midnight")?;
    // First instant of the civil date: earliest on a fold, end of the gap
    // if midnight was skipped. A wholly skipped date is an empty interval.
    zone.from_local_datetime(&local)
        .earliest()
        .or_else(|| GapInfo::new(&local, &zone)?.end)
        .map(|at| at.to_utc())
        .ok_or_else(|| "unrepresentable digest midnight".into())
}

fn yesterday(zone: Tz, date: NaiveDate) -> Result<DateTime<Utc>> {
    midnight(zone, date.pred_opt().ok_or("missing previous date")?)
}

fn records(
    reader: &MemoryReader,
    name: &str,
    kind: &str,
) -> Result<Vec<(cynosure_contract::types::EntityId, Bindings)>> {
    let selector = selector(name, kind)?;
    let filter = SlotFilter {
        selector: selector.clone(),
        value: None,
    };
    let mut records = Vec::new();
    let mut after = None;
    loop {
        let ids = reader.find_slots(std::slice::from_ref(&filter), after.as_ref(), 128)?;
        if ids.is_empty() {
            return Ok(records);
        }
        after = ids.last().cloned();
        for id in ids {
            if let Some(fields) = record(reader, &id, &selector)? {
                records.push((id, fields));
            }
        }
    }
}

fn selector(name: &str, kind: &str) -> Result<SlotSelector> {
    Ok(SlotSelector {
        name: Some(name.try_into()?),
        type_id: kind.into(),
    })
}

fn record(
    reader: &MemoryReader,
    id: &cynosure_contract::types::EntityId,
    selector: &SlotSelector,
) -> Result<Option<Bindings>> {
    match reader.lookup_slot(id, selector)? {
        SlotLookup::Missing => Ok(None),
        SlotLookup::Unique { entry, .. } => match entry.slot.value {
            Value::Record(fields) => Ok(Some(fields)),
            _ => Err("invalid named digest record".into()),
        },
        SlotLookup::Ambiguous(_) => Err("ambiguous named digest slot".into()),
    }
}

fn text(fields: &Bindings, key: &str) -> Result<String> {
    match fields.get(key) {
        Some(Value::Text(value)) => Ok(value.clone()),
        _ => Err("missing digest text field".into()),
    }
}

pub(super) fn day(reader: &MemoryReader, at: DateTime<Utc>, zone: Tz) -> Result<DigestDay> {
    let local = at.with_timezone(&zone);
    let date = local.date_naive();
    let start = midnight(zone, date)?;
    let end = midnight(zone, date.succ_opt().ok_or("missing next date")?)?;
    let since = yesterday(zone, date)?;
    let mut meetings = Vec::new();
    let mut meetings_since_yesterday = 0;
    for (_, fields) in records(reader, "meeting", "Meeting")? {
        let begins = timestamp(&fields, "start")?;
        let finishes = timestamp(&fields, "end")?;
        if begins >= finishes {
            return Err("meeting ends before or at its start".into());
        }
        if (since..=at).contains(&finishes) {
            meetings_since_yesterday += 1;
        }
        if begins < end && finishes > start {
            meetings.push((
                begins,
                DigestMeeting {
                    title: text(&fields, "summary")?,
                    start: begins.to_rfc3339(),
                    end: finishes.to_rfc3339(),
                    // The collector reads the calendar; grouping is the agent's choice.
                    group: None,
                },
            ));
        }
    }
    meetings.sort_by(|a, b| (a.0, &a.1.title).cmp(&(b.0, &b.1.title)));
    let assignment = selector("assignment", "Assignment")?;
    let mut overdue = Vec::new();
    for (id, fields) in records(reader, "task", "Task")? {
        // Task imported due values encode a civil deadline, not a midnight
        // time-of-day promise. Do not call today's date overdue this morning.
        // The two slot types don't define a shared lifecycle vocabulary.
        if !matches!(
            text(&fields, "status")?.trim().to_lowercase().as_str(),
            "новая" | "в работе" | "просрочена" | "open" | "in progress" | "overdue"
        ) {
            continue;
        }
        if let Some(slot) = record(reader, &id, &assignment)? {
            let due = timestamp(&slot, "due")?;
            if due < start {
                overdue.push((
                    due,
                    DigestOverdue {
                        entity: id.0,
                        title: text(&fields, "title")?,
                        due: due.to_rfc3339(),
                    },
                ));
            }
        }
    }
    overdue.sort_by(|a, b| (a.0, &a.1.entity).cmp(&(b.0, &b.1.entity)));
    Ok(DigestDay {
        date: date.to_string(),
        time_zone: zone.name().into(),
        scheduled_at: at.to_rfc3339(),
        meetings: meetings.into_iter().map(|(_, m)| m).collect(),
        overdue: overdue.into_iter().map(|(_, t)| t).collect(),
        meetings_since_yesterday,
        mail_since_yesterday: 0,
        groups: vec![],
    })
}

pub(super) async fn mail_count(journal: &dyn Journal, at: DateTime<Utc>, zone: Tz) -> Result<u32> {
    let since = yesterday(zone, at.with_timezone(&zone).date_naive())?;
    let stream = StreamKey {
        plugin: mail::PLUGIN.into(),
        direction: Direction::Inbound,
    };
    let mut cursor = 0;
    let mut ids = std::collections::HashSet::new();
    loop {
        let page = journal.read_after(stream.clone(), cursor, 128).await?;
        if page.is_empty() {
            return Ok(ids.len().try_into()?);
        }
        for row in page {
            cursor = row.sequence;
            if let Payload::Event {
                event,
                run: None,
                value: Value::Record(fields),
            } = row.payload
                && event == mail::RECEIVED
                && (since..=at).contains(&timestamp(&fields, "received")?)
            {
                ids.insert(text(&fields, "id")?);
            }
        }
    }
}
