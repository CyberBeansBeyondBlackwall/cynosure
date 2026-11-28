//! Read-only work report: receipts confirm effects; scheduler times describe runs.
pub(crate) mod receipts;

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use cynosure_contract::chat::ChatText;
use cynosure_memory_store::MemoryReader;
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use crate::{Result, UserHost, assignment_followup, automation::AutomationCase, morning_digest};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkPerson {
    pub id: Option<String>,
    pub name: String,
}

impl WorkPerson {
    pub(crate) fn from_mailbox(reader: &MemoryReader, email: &str, name: &str) -> Result<Self> {
        let id = crate::web::entity_profile::person_by_mailbox(reader, email)?;
        Ok(Self {
            id: id.map(|id| id.0),
            name: name.into(),
        })
    }

    fn resolve_legacy_id(&mut self, reader: &MemoryReader) -> Result<()> {
        if let Some(id) = &self.id
            && Uuid::parse_str(id).is_err()
        {
            self.id = crate::web::entity_profile::person_by_mailbox(reader, id)?.map(|id| id.0);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkEvidence {
    Mail { person: WorkPerson, source: String },
    Status { person: WorkPerson },
    Archive { category: String },
}

#[derive(Debug, Serialize, Deserialize, TS)]
pub struct WorkScenario {
    pub title: String,
    pub rule_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, TS)]
pub struct WorkMail {
    pub person: WorkPerson,
    pub subject: String,
    pub source: String,
}

#[derive(Debug, Serialize, Deserialize, TS)]
pub struct WorkReceipt {
    pub id: String,
    pub action: ChatText,
    pub note: ChatText,
    pub mail: Option<WorkMail>,
    pub scenario: WorkScenario,
}

#[derive(Debug, Serialize, Deserialize, TS)]
pub struct WorkStatus {
    pub person: WorkPerson,
    pub action: ChatText,
}

#[derive(Debug, Serialize, Deserialize, TS)]
pub struct WorkRun {
    pub id: String,
    pub at: String,
    // What the assistant will do, in the future tense.
    pub label: String,
    // The same action once the run is done, in the past tense.
    pub done_label: String,
    pub state: WorkRunState,
    pub scenario: WorkScenario,
}

#[derive(Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum WorkRunState {
    Planned,
    Due,
    Triggered,
}

#[derive(Debug, Serialize, Deserialize, TS)]
pub struct AssistantWork {
    pub time_zone: String,
    pub mail: Vec<WorkReceipt>,
    pub other: Vec<WorkReceipt>,
    pub statuses: Vec<WorkStatus>,
    pub archived: BTreeMap<String, u32>,
    pub plan: Vec<WorkRun>,
    /// Mail rows the morning's agent folded into «Остальное».
    #[serde(default)]
    pub folded: Vec<WorkReceipt>,
}

impl AssistantWork {
    pub(crate) fn resolve_legacy_people(&mut self, reader: &MemoryReader) -> Result<()> {
        for row in self
            .mail
            .iter_mut()
            .chain(&mut self.other)
            .chain(&mut self.folded)
        {
            if let Some(mail) = &mut row.mail {
                mail.person.resolve_legacy_id(reader)?;
            }
        }
        for row in &mut self.statuses {
            row.person.resolve_legacy_id(reader)?;
        }
        Ok(())
    }

    /// Move the mail rows the morning summary folded into «Остальное».
    pub(crate) fn fold(&mut self, ids: &[String]) {
        let (folded, mail) = std::mem::take(&mut self.mail)
            .into_iter()
            .partition(|row| ids.contains(&row.id));
        self.mail = mail;
        self.folded = folded;
    }
}

#[derive(Deserialize)]
pub(crate) struct SourceMail {
    pub subject: String,
    pub from_name: String,
    pub received: String,
    pub body: String,
}

/// A report row heading is a topic, never a question: drop reply and forward
/// prefixes and question marks that email subjects carry.
pub(crate) fn topic(subject: &str) -> String {
    let mut text = subject.trim();
    loop {
        let lower = text.to_lowercase();
        let Some(prefix) = ["re:", "fwd:", "fw:", "отв:", "пересл:", "ответ:"]
            .into_iter()
            .find(|p| lower.starts_with(p))
        else {
            break;
        };
        text = text[prefix.len()..].trim_start();
    }
    let topic = text
        .split(['?', '？', '¿', '⁇', '⁈', '⁉', '‽'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(". ");
    if topic.is_empty() {
        "Без темы".into()
    } else {
        topic
    }
}

pub(crate) fn source_mail(host: &UserHost, source: &str) -> Result<Option<SourceMail>> {
    if !source.starts_with("demo:inbox.csv:") {
        return Ok(None);
    }
    host.memory
        .reader()
        .source(source)?
        .map(|raw| serde_json::from_str(&raw).map_err(Into::into))
        .transpose()
}

pub(crate) async fn report(
    host: &UserHost,
    zone: Tz,
    date: NaiveDate,
    after: Option<DateTime<Utc>>,
    through: DateTime<Utc>,
) -> Result<AssistantWork> {
    let mut work = AssistantWork {
        time_zone: zone.name().into(),
        mail: vec![],
        other: vec![],
        statuses: vec![],
        archived: BTreeMap::new(),
        plan: vec![],
        folded: vec![],
    };
    let receipts = receipts::between(host.journal.as_ref(), after, through).await?;
    let reader = host.memory.reader();
    let mut statuses = BTreeMap::new();
    for effect in receipts.into_iter().rev() {
        let mail = match effect.evidence {
            Some(WorkEvidence::Mail { mut person, source }) => {
                person.resolve_legacy_id(&reader)?;
                source_mail(host, &source)?.map(|mail| WorkMail {
                    person,
                    subject: topic(&mail.subject),
                    source,
                })
            }
            Some(WorkEvidence::Status { mut person }) => {
                let stored_id = person.id.clone();
                person.resolve_legacy_id(&reader)?;
                let key = person.id.clone().or(stored_id).unwrap_or(effect.id);
                statuses.entry(key).or_insert(WorkStatus {
                    person,
                    action: effect.action,
                });
                continue;
            }
            Some(WorkEvidence::Archive { category }) => {
                *work.archived.entry(category).or_default() += 1;
                continue;
            }
            None => None,
        };
        let is_mail = mail.is_some();
        let row = WorkReceipt {
            id: effect.id,
            action: effect.action,
            note: effect.reason,
            mail,
            scenario: WorkScenario {
                title: if effect.rule.id == AutomationCase::ID {
                    "Контроль поручений".into()
                } else {
                    effect.rule.label
                },
                rule_revision: Some(effect.rule.revision),
                name: Some(if effect.rule.id == AutomationCase::ID {
                    crate::demo_starters::DEADLINES.into()
                } else {
                    effect.rule.id
                }),
            },
        };
        if is_mail {
            work.mail.push(row);
        } else {
            work.other.push(row);
        }
    }
    work.statuses = statuses.into_values().collect();
    let now = host.clock.now_ms();
    for run in host.work_schedule(zone, date).await? {
        let (name, title, label, done_label) = match run.event.as_str() {
            assignment_followup::EVENT | crate::demo_starters::DEADLINES => (
                crate::demo_starters::DEADLINES,
                "Контроль поручений",
                "Проверю поручения и сроки",
                "Проверил поручения и сроки",
            ),
            morning_digest::EVENT => (
                morning_digest::EVENT,
                "Утренняя сводка",
                "Соберу утреннюю сводку",
                "Собрал утреннюю сводку",
            ),
            _ => continue,
        };
        work.plan.push(WorkRun {
            id: format!("{}:{}", run.id, run.at.timestamp_millis()),
            at: run.at.to_rfc3339(),
            label: label.into(),
            done_label: done_label.into(),
            state: if run.triggered {
                WorkRunState::Triggered
            } else if run.at.timestamp_millis() <= now {
                WorkRunState::Due
            } else {
                WorkRunState::Planned
            },
            scenario: WorkScenario {
                title: title.into(),
                rule_revision: None,
                name: Some(name.into()),
            },
        });
    }
    Ok(work)
}

#[derive(Debug, Serialize, Deserialize, TS)]
pub struct WorkConversation {
    pub sender: String,
    pub received: String,
    pub body: String,
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    };

    use cynosure_contract::{chat::plain, clock::Clock};
    use cynosure_flow_executor::Status;

    use super::*;
    use crate::{NoModel, UserStorage};
    use receipts::{CompletedEffect, RuleProvenance, record_completed_effect};

    struct TestClock(AtomicI64);
    impl Clock for TestClock {
        fn now_ms(&self) -> i64 {
            self.0.load(Ordering::Relaxed)
        }
    }

    #[test]
    fn report_headings_are_topics_without_questions() {
        assert_eq!(topic("Re: Fwd: Сдвинуть статус?"), "Сдвинуть статус");
        assert_eq!(topic("RE: Бюджет? Срочно"), "Бюджет. Срочно");
        assert_eq!(
            topic("Перенос встречи по e-commerce"),
            "Перенос встречи по e-commerce"
        );
        assert_eq!(topic(" ?? "), "Без темы");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_due_and_dispatched_are_not_completed_work() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let zone = chrono_tz::Europe::Moscow;
        let start: DateTime<Utc> = "2026-12-10T05:00:00Z".parse()?;
        let clock = Arc::new(TestClock(AtomicI64::new(start.timestamp_millis())));
        let host = assignment_followup::open_with_digest(
            UserStorage::new(dir.path().join("state.db"), clock.clone())?,
            zone.name(),
            Default::default(),
            Arc::new(NoModel),
            true,
        )?;
        let schedule = assignment_followup::create_schedule(&host, "50 14 * * *".into()).await?;
        for _ in 0..20 {
            host.drive_once().await;
            if matches!(host.status(&schedule).await?, Status::Completed { .. }) {
                break;
            }
        }
        let date = start.with_timezone(&zone).date_naive();
        let planned = report(&host, zone, date, Some(start), start).await?;
        assert_eq!(planned.plan.len(), 1);
        assert_eq!(planned.plan[0].state, WorkRunState::Planned);
        assert_eq!(planned.plan[0].at, "2026-12-10T11:50:00+00:00");
        let noon: DateTime<Utc> = "2026-12-10T12:00:00Z".parse()?;
        clock.0.store(noon.timestamp_millis(), Ordering::Relaxed);
        let due = report(&host, zone, date, Some(start), noon).await?;
        assert_eq!(due.plan[0].state, WorkRunState::Due);
        assert!(due.other.is_empty());
        host.tick_scheduler().await?;
        let triggered = report(&host, zone, date, Some(start), noon).await?;
        assert_eq!(triggered.plan[0].state, WorkRunState::Triggered);
        assert!(triggered.other.is_empty());
        let receipt = |id: &str, evidence| CompletedEffect {
            id: id.into(),
            completed_at_ms: noon.timestamp_millis(),
            action: plain("Recorded locally"),
            reason: plain("Synthetic source"),
            rule: RuleProvenance {
                id: "test".into(),
                revision: "1".into(),
                label: "Test".into(),
            },
            evidence,
        };
        let person = WorkPerson {
            id: Some("1".into()),
            name: "Test Person".into(),
        };
        for entry in [
            receipt("local", None),
            receipt(
                "archive",
                Some(WorkEvidence::Archive {
                    category: "Newsletters".into(),
                }),
            ),
            receipt(
                "status-1",
                Some(WorkEvidence::Status {
                    person: person.clone(),
                }),
            ),
            receipt("status-2", Some(WorkEvidence::Status { person })),
        ] {
            record_completed_effect(&host, &entry).await?;
            record_completed_effect(&host, &entry).await?;
        }
        let completed = report(&host, zone, date, Some(start), noon).await?;
        assert_eq!(completed.other.len(), 1);
        assert_eq!(completed.statuses.len(), 1);
        assert_eq!(completed.archived.get("Newsletters"), Some(&1));
        assert!(completed.mail.is_empty());
        Ok(())
    }
}
