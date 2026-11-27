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

/// What the agent step chooses from, read at the scheduled instant.
pub(super) async fn candidates(
    host: &crate::UserHost,
    day: &DigestDay,
    at: DateTime<Utc>,
    zone: Tz,
) -> Result<super::Candidates> {
    use super::compose::{
        Candidates, DecisionCandidate, EntityCandidate, MeetingCandidate, PlanCandidate,
        ReceiptCandidate, TaskCandidate, TaskKind,
    };
    use crate::todo::{TodoContent, TodoStatus};
    use cynosure_contract::chat::TextPart;
    let flat = |text: &cynosure_contract::chat::ChatText| {
        text.iter()
            .map(|part| match part {
                TextPart::Text { text } => text.as_str(),
                TextPart::Entity { label, .. } => label.as_str(),
            })
            .collect::<String>()
    };
    let date = at.with_timezone(&zone).date_naive();
    let decisions = host
        .chat
        .pending_pages()?
        .into_iter()
        .map(|page| DecisionCandidate {
            id: page.id.0.to_string(),
            question: flat(&page.card.question),
        })
        .collect();
    let view = host.todo.view(date)?;
    let tasks = view
        .mail
        .iter()
        .chain(&view.actions)
        .filter(|row| row.status == TodoStatus::Open)
        .map(|row| {
            let (kind, text) = match &row.content {
                TodoContent::Mail {
                    sender, subject, ..
                } => (TaskKind::Mail, format!("{sender} · {subject}")),
                TodoContent::Action { title, .. } => (TaskKind::Action, title.clone()),
            };
            TaskCandidate {
                id: row.id.clone(),
                kind,
                text,
                why: row.why.clone(),
                carried: row.carried.clone(),
            }
        })
        .collect();
    // The same window as the morning's «Работа ассистента».
    let after = date
        .pred_opt()
        .and_then(|day| day.and_hms_opt(0, 0, 0))
        .and_then(|local| local.and_local_timezone(zone).earliest())
        .map(|local| local.to_utc());
    // Receipts the report cannot read stay out of the candidates and keep
    // their own rows; the summary still comes.
    let work = match crate::assistant_work::report(host, zone, date, after, at).await {
        Ok(work) => work,
        Err(err) => {
            eprintln!("morning candidates: assistant work unavailable: {err}");
            crate::assistant_work::AssistantWork {
                time_zone: zone.name().into(),
                mail: vec![],
                other: vec![],
                statuses: vec![],
                archived: Default::default(),
                plan: vec![],
                folded: vec![],
            }
        }
    };
    let mut entities: Vec<EntityCandidate> = vec![];
    let receipts = work
        .mail
        .iter()
        .filter_map(|row| {
            let mail = row.mail.as_ref()?;
            if !entities.iter().any(|e| e.id == mail.person.id) {
                entities.push(EntityCandidate {
                    id: mail.person.id.clone(),
                    name: mail.person.name.clone(),
                });
            }
            Some(ReceiptCandidate {
                id: row.id.clone(),
                person: mail.person.name.clone(),
                topic: mail.subject.clone(),
                action: flat(&row.action),
            })
        })
        .collect();
    let mut folded_counts = work.archived.clone();
    if !work.statuses.is_empty() {
        folded_counts.insert("статусы от команды".into(), work.statuses.len().try_into()?);
    }
    Ok(Candidates {
        date: day.date.clone(),
        time_zone: day.time_zone.clone(),
        task_limit: host.todo.cap(),
        decisions,
        tasks,
        receipts,
        folded_counts,
        plan: work
            .plan
            .iter()
            .map(|run| PlanCandidate {
                at: run.at.clone(),
                label: run.label.clone(),
                state: format!("{:?}", run.state).to_lowercase(),
            })
            .collect(),
        meetings: day
            .meetings
            .iter()
            .enumerate()
            .map(|(i, m)| MeetingCandidate {
                index: i as u32,
                title: m.title.clone(),
                start: m.start.clone(),
                end: m.end.clone(),
            })
            .collect(),
        entities,
    })
}
