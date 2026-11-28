use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, Utc, Weekday};
use chrono_tz::Tz;
use cynosure_contract::{
    channel::{Direction, Payload, RunId, StreamKey},
    journal::Journal,
    types::{EntityId, Value},
};
use cynosure_memory_store::MemoryReader;
use serde::Deserialize;

use super::store::{Destination, Item};
use super::{Store, TodoContent, TodoLetter};
use crate::{Result, UserHost};

pub const MONDAY: &str = "todo-monday";

/// Trusted scenario output, not a browser write API. Eligibility is supplied
/// by the producer; display metadata for mail is read from the imported source.
#[derive(Deserialize)]
pub struct Candidate {
    pub source: String,
    pub why: String,
    #[serde(deserialize_with = "local_date")]
    pub date: NaiveDate,
    #[serde(flatten)]
    pub selection: Selection,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Selection {
    Reply {
        person: Option<String>,
    },
    HandsOnly {
        title: String,
        entity: Option<String>,
        #[serde(default)]
        monday: bool,
    },
}

#[derive(Deserialize)]
struct ImportedMail {
    from_name: String,
    from_email: String,
    subject: String,
    body: String,
    received: String,
}

impl ImportedMail {
    fn received_at(&self) -> Result<DateTime<Utc>> {
        Ok(
            NaiveDateTime::parse_from_str(&self.received, "%Y-%m-%d %H:%M")?
                .and_local_timezone(chrono_tz::Europe::Moscow)
                .single()
                .ok_or("invalid inbox local time")?
                .to_utc(),
        )
    }
}

pub(crate) fn mail_item_id(source: &str) -> String {
    format!("mail:{source}")
}

pub(crate) fn action_item_id(source: &str, title: &str) -> String {
    format!("action:{}:{source}:{title}", source.len())
}

fn mail(reader: &MemoryReader, source: &str) -> Result<ImportedMail> {
    if !source.starts_with("demo:inbox.csv:") {
        return Err("todo reply requires an imported inbox source".into());
    }
    let raw = reader.source(source)?.ok_or("todo inbox source missing")?;
    Ok(serde_json::from_str(&raw).map_err(|_| "invalid todo inbox fields")?)
}

impl UserHost {
    pub fn admit_todos(&self, candidates: Vec<Candidate>, zone: Tz) -> Result<()> {
        let at = timestamp(self.clock.now_ms())?;
        let today = at.with_timezone(&zone).date_naive();
        let reader = self.memory.reader();
        // Return check diagnostics to the agent before admitting anything.
        crate::widget_checks::into_result(crate::widget_checks::todo_candidates(
            &reader,
            &candidates,
        )?)?;
        let mut items = Vec::new();
        for candidate in candidates {
            if candidate.date > today
                || candidate.why.trim().is_empty()
                || candidate.why.contains('\n')
            {
                return Err("todo needs an eligible local date and a one-line reason".into());
            }
            let source = candidate.source;
            let (id, content, destination) = match candidate.selection {
                Selection::Reply { person } => {
                    let mail = mail(&reader, &source)?;
                    let received = mail.received_at()?;
                    if received > at || received.with_timezone(&zone).date_naive() > candidate.date
                    {
                        return Err("todo reply cannot predate the inbox source".into());
                    }
                    check_entity(&reader, &person)?;
                    (
                        mail_item_id(&source),
                        TodoContent::Mail {
                            sender: mail.from_name,
                            email: mail.from_email,
                            subject: mail.subject,
                            reply_url: None,
                            person,
                        },
                        Destination::Today,
                    )
                }
                Selection::HandsOnly {
                    title,
                    entity,
                    monday,
                } => {
                    if reader.source(&source)?.is_none() || title.trim().is_empty() {
                        return Err("todo action needs an existing source and title".into());
                    }
                    check_entity(&reader, &entity)?;
                    let id = action_item_id(&source, &title);
                    (
                        id,
                        TodoContent::Action { title, entity },
                        if monday {
                            Destination::Monday
                        } else {
                            Destination::Today
                        },
                    )
                }
            };
            items.push(Item {
                id,
                source,
                why: candidate.why,
                content,
                date: candidate.date,
                destination,
            });
        }
        self.todo.admit(items)
    }

    pub(crate) fn open_mail_reply_count(
        &self,
        after: DateTime<Utc>,
        through: DateTime<Utc>,
    ) -> Result<usize> {
        let reader = self.memory.reader();
        let mut count = 0;
        for source in self.todo.open_reply_sources()? {
            let received = mail(&reader, &source)?.received_at()?;
            count += usize::from(after < received && received <= through);
        }
        Ok(count)
    }
}

fn check_entity(reader: &MemoryReader, entity: &Option<String>) -> Result<()> {
    if let Some(id) = entity
        && reader.slot_entity(&EntityId(id.clone()))?.is_none()
    {
        return Err("todo entity link does not resolve".into());
    }
    Ok(())
}

fn timestamp(ms: i64) -> Result<DateTime<Utc>> {
    DateTime::from_timestamp_millis(ms).ok_or_else(|| "invalid todo clock".into())
}

pub(crate) fn letter(reader: &MemoryReader, source: &str) -> Result<TodoLetter> {
    Ok(TodoLetter {
        body: mail(reader, source)?.body,
    })
}

pub async fn create_monday_schedule(host: &UserHost, minute: u32, hour: u32) -> Result<RunId> {
    if minute > 59 || hour > 23 {
        return Err("invalid Monday schedule time".into());
    }
    crate::assignment_followup::create_event_schedule(
        host,
        MONDAY,
        format!("{minute} {hour} * * MON"),
    )
    .await
}

pub(super) async fn tick(store: &Store, journal: &dyn Journal, zone: Tz) -> Result<()> {
    let stream = StreamKey {
        plugin: crate::scheduler::PLUGIN.into(),
        direction: Direction::Inbound,
    };
    for row in journal.read_after(stream, store.cursor()?, 128).await? {
        let date = if let Payload::Event {
            event,
            run: None,
            value: Value::Record(fields),
        } = row.payload
            && event == MONDAY
        {
            let Some(Value::Time(at)) = fields.get("scheduled_at") else {
                return Err("missing todo schedule time".into());
            };
            let local = DateTime::parse_from_rfc3339(at)?.with_timezone(&zone);
            (local.weekday() == Weekday::Mon).then(|| local.date_naive())
        } else {
            None
        };
        store.scheduled(row.sequence, date)?;
    }
    Ok(())
}

fn local_date<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<NaiveDate, D::Error> {
    String::deserialize(d)?
        .parse()
        .map_err(serde::de::Error::custom)
}
