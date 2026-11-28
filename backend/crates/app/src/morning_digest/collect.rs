use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use chrono_tz::{GapInfo, Tz};
use cynosure_contract::{
    channel::{Direction, Payload, StreamKey},
    journal::Journal,
    slot::SlotSelector,
    types::{Bindings, EntityId, Value},
};
use cynosure_memory_store::{
    MemoryReader, SlotFilter, SlotLookup, SlotTimeFilter, TimeBound, TimeComparison,
};

use super::{DigestDay, DigestMeeting, DigestOverdue};
use crate::{Result, mail, widget_checks};

pub(super) fn timestamp(fields: &Bindings, key: &str) -> Result<DateTime<Utc>> {
    let Some(Value::Time(at)) = fields.get(key) else {
        return Err("missing digest timestamp".into());
    };
    Ok(DateTime::parse_from_rfc3339(at)?.to_utc())
}

pub(crate) fn midnight(zone: Tz, date: NaiveDate) -> Result<DateTime<Utc>> {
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
    bounds: Vec<TimeBound>,
) -> Result<Vec<(EntityId, Bindings)>> {
    let selector = selector(name, kind)?;
    let (filters, time) = if bounds.is_empty() {
        (
            vec![SlotFilter {
                selector: selector.clone(),
                value: None,
            }],
            vec![],
        )
    } else {
        (
            vec![],
            vec![SlotTimeFilter {
                selector: selector.clone(),
                bounds,
            }],
        )
    };
    let mut records = Vec::new();
    let mut after = None;
    loop {
        let ids = reader.find_slots_with_time(&filters, &[], &time, after.as_ref(), 128)?;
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
    let meetings_since_yesterday = read_meetings(
        reader,
        vec![
            meeting_bound("end", TimeComparison::Ge, since),
            meeting_bound("end", TimeComparison::Le, at),
        ],
    )?
    .len()
    .try_into()?;
    let meetings = meetings_overlapping(reader, start, end)?;
    let assignment = selector("assignment", "Assignment")?;
    let mut overdue = Vec::new();
    for (id, fields) in records(reader, "task", "Task", vec![])? {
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
        meetings: meetings.into_iter().map(|(_, meeting)| meeting).collect(),
        overdue: overdue.into_iter().map(|(_, t)| t).collect(),
        meetings_since_yesterday,
        mail_since_yesterday: 0,
        groups: vec![],
    })
}

struct Meeting {
    entity: EntityId,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    title: String,
}

fn meeting_bound(field: &str, op: TimeComparison, at: DateTime<Utc>) -> TimeBound {
    TimeBound {
        field: Some(field.into()),
        op,
        at: at.to_rfc3339(),
    }
}

fn read_meetings(reader: &MemoryReader, bounds: Vec<TimeBound>) -> Result<Vec<Meeting>> {
    records(reader, "meeting", "Meeting", bounds)?
        .into_iter()
        .map(|(entity, fields)| {
            let start = timestamp(&fields, "start")?;
            let end = timestamp(&fields, "end")?;
            if start >= end {
                return Err("meeting ends before or at its start".into());
            }
            Ok(Meeting {
                entity,
                start,
                end,
                title: text(&fields, "summary")?,
            })
        })
        .collect()
}

pub(crate) fn meetings_overlapping(
    reader: &MemoryReader,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> Result<Vec<(EntityId, DigestMeeting)>> {
    if start >= end {
        return Ok(vec![]);
    }
    let mut meetings = read_meetings(
        reader,
        vec![
            meeting_bound("start", TimeComparison::Lt, end),
            meeting_bound("end", TimeComparison::Gt, start),
        ],
    )?;
    meetings.sort_by(|a, b| (a.start, &a.title).cmp(&(b.start, &b.title)));
    Ok(meetings
        .into_iter()
        .map(|m| {
            (
                m.entity,
                DigestMeeting {
                    title: m.title,
                    start: m.start.to_rfc3339(),
                    end: m.end.to_rfc3339(),
                    group: None,
                },
            )
        })
        .collect())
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
        PreviousMorning, ReceiptCandidate, TaskCandidate, TaskKind, Window,
    };
    use std::collections::HashSet;
    fn tasks_open(tasks: &[TaskCandidate]) -> HashSet<String> {
        tasks.iter().map(|t| t.id.clone()).collect()
    }
    use crate::todo::{TodoContent, TodoStatus};
    use cynosure_contract::chat::TextPart;
    let flat = |text: &cynosure_contract::chat::ChatText| {
        text.iter()
            .map(|part| match part {
                TextPart::Text { text } => text.as_str(),
                TextPart::Entity { label, .. } | TextPart::Mail { label, .. } => label.as_str(),
            })
            .collect::<String>()
    };
    let date = at.with_timezone(&zone).date_naive();
    let reader = host.memory.reader();
    let local =
        |ms: i64| DateTime::from_timestamp_millis(ms).map(|t| t.with_timezone(&zone).to_rfc3339());
    let previous = host.chat.latest_morning()?;
    let since = match &previous {
        Some(message) => {
            DateTime::from_timestamp_millis(message.at_ms.parse()?).ok_or("invalid morning time")?
        }
        None => yesterday(zone, date)?,
    };
    // Each pending page with the request behind it: the asking letter, its
    // repeats, who asked and since when. Pages without mail keep their text.
    let pages = host.chat.pending_pages()?;
    let bound: std::collections::HashMap<_, _> = host
        .chat
        .authorities()?
        .into_iter()
        .filter_map(|(link, authority, _)| Some((link.page?, authority)))
        .collect();
    let mut evidence = std::collections::HashMap::new();
    for e in host.list_mail_decisions(64).await? {
        evidence.insert(serde_json::to_string(&e.exact_ref.authority)?, e);
    }
    let mut asked_by = std::collections::HashMap::new();
    let mut decisions = Vec::with_capacity(pages.len());
    for page in &pages {
        let id = page.id.0.to_string();
        let mut decision = DecisionCandidate {
            id: id.clone(),
            question: flat(&page.card.question),
            request: page.card.draft.as_ref().map(|d| {
                let caption = flat(&d.caption);
                if caption.trim().is_empty() {
                    d.text.clone()
                } else {
                    format!("{caption}: {}", d.text)
                }
            }),
            ..Default::default()
        };
        if let Some(authority) = bound.get(&page.id)
            && let Some(e) = evidence.get(&serde_json::to_string(authority)?)
        {
            let original = &e.original;
            asked_by.insert(original.letter_source.clone(), id.clone());
            decision.requester = original.requester().map(Into::into);
            if page.requester_plural.is_none()
                || !widget_checks::mail_card(
                    &reader,
                    &page.card.question,
                    page.card.extra.as_ref(),
                    decision.request.as_deref().unwrap_or_default(),
                )?
                .is_empty()
            {
                decision.mail_card_source =
                    Some(format!("{}\n{}", original.subject, original.body_excerpt));
            }
            decision.since = local(original.original_received_at);
            host.chat.record_wait(
                authority,
                original.requester(),
                original.original_received_at,
            )?;
            if let Some(letter) =
                crate::triage::ingest::mail_entity_for_source(&reader, &original.letter_source)?
            {
                let (outcomes, waits) = super::investigate::known(&reader, &letter)?;
                decision.known_outcomes = outcomes;
                decision.known_waits_for = waits;
                decision.letter = Some(letter.0);
            }
            for (source, _) in host.chat.repeat_sources(authority)? {
                if let Some(letter) =
                    crate::triage::ingest::mail_entity_for_source(&reader, &source)?
                {
                    decision.repeats.push(letter.0);
                }
                asked_by.insert(source, id.clone());
            }
        }
        decisions.push(decision);
    }
    let letters = letters_between(&reader, since, at, &asked_by)?;
    let view = host.todo.view(date)?;
    let tasks: Vec<TaskCandidate> = view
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
            if let Some(id) = &mail.person.id
                && !entities.iter().any(|e| e.id == *id)
            {
                entities.push(EntityCandidate {
                    id: id.clone(),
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
    let pending: HashSet<String> = decisions
        .iter()
        .map(|d: &DecisionCandidate| d.id.clone())
        .collect();
    let open: HashSet<String> = tasks_open(&tasks);
    let previous = match previous {
        Some(message) => match message.body {
            cynosure_contract::chat::ChatBody::Morning {
                date,
                pages,
                summary,
                ..
            } => Some(PreviousMorning {
                date,
                decisions: pages
                    .iter()
                    .map(|p| p.id.0.to_string())
                    .filter(|id| pending.contains(id))
                    .collect(),
                tasks: summary
                    .map(|s| s.tasks)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|id| open.contains(id))
                    .collect(),
                plan: host
                    .chat
                    .assistant_work(message.id)?
                    .map(|work| {
                        work.plan
                            .iter()
                            .map(|run| PlanCandidate {
                                at: run.at.clone(),
                                label: run.label.clone(),
                                state: format!("{:?}", run.state).to_lowercase(),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            }),
            _ => None,
        },
        None => None,
    };
    Ok(Candidates {
        window: Window {
            since: since.with_timezone(&zone).to_rfc3339(),
            until: at.with_timezone(&zone).to_rfc3339(),
            previous_morning: previous.as_ref().map(|p| p.date.clone()),
        },
        letters,
        previous,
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

/// Letters received in `(since, until]`, from memory, with the decision each
/// asked for or repeated.
fn letters_between(
    reader: &MemoryReader,
    since: DateTime<Utc>,
    until: DateTime<Utc>,
    asked_by: &std::collections::HashMap<String, String>,
) -> Result<Vec<super::compose::LetterCandidate>> {
    let person = selector("person", "Person")?;
    let mut letters = vec![];
    for (id, fields) in records(reader, "ingested_mail", "IngestedMail", vec![])? {
        let received = timestamp(&fields, "received")?;
        if received <= since || received > until {
            continue;
        }
        let name = match fields.get("sender") {
            Some(Value::List(refs)) => match refs.first() {
                Some(Value::EntityRef(sender)) => {
                    record(reader, sender, &person)?.and_then(|p| text(&p, "name").ok())
                }
                _ => None,
            },
            _ => None,
        };
        letters.push((
            received,
            super::compose::LetterCandidate {
                entity: id.0,
                from: name.unwrap_or(text(&fields, "from_email")?),
                subject: text(&fields, "subject")?,
                received: match fields.get("received") {
                    Some(Value::Time(at)) => at.clone(),
                    _ => received.to_rfc3339(),
                },
                summary: text(&fields, "summary")?,
                decision: asked_by.get(&text(&fields, "source")?).cloned(),
            },
        ));
    }
    letters.sort_by(|a, b| (a.0, &a.1.entity).cmp(&(b.0, &b.1.entity)));
    Ok(letters.into_iter().map(|(_, l)| l).collect())
}
