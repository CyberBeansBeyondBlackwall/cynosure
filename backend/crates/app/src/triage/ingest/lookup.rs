use super::{Ingestion, effects, recovery};
use crate::{Result, UserHost, todo, triage::as_text};
use chrono::DateTime;
use cynosure_contract::{channel::RunId, types::Value};
use cynosure_llm_client::{
    MailDecisionPage, MailDecisionQuery, OpenMailDecision, OpenMailTask, PriorMailEvidence,
    ThinkError,
};

impl Ingestion {
    pub(super) async fn open_tasks_before(
        &self,
        host: &UserHost,
        sequence_cutoff: u64,
        received_cutoff: i64,
    ) -> Result<Vec<OpenMailTask>> {
        // Manager tasks are identified by the original accepted ingestion plan.
        // Source-backed rows from other workflows can refer to the same letter.
        let candidates = {
            let db = self.db.lock().expect("mail ingestion db");
            let mut query = db.prepare(
                "SELECT t.id,t.source,t.why,json_extract(i.plan,'$.intent.ManagerTask.kind'),
                        json_extract(i.plan,'$.summary'),json_extract(i.owner,'$.run')
                 FROM todo_item t JOIN mail_ingestion_v1 i ON i.source=t.source
                 WHERE t.state='open' AND t.admitted IS NOT NULL AND i.status='applied'
                   AND json_type(i.plan,'$.intent.ManagerTask')='object'
                 ORDER BY t.admitted DESC,t.id",
            )?;
            query
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        RunId(row.get(5)?),
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let reader = host.memory.reader();
        let mut tasks = Vec::new();
        for (task_ref, source, reason, kind, summary, run) in candidates {
            let expected_id = match kind.as_str() {
                "manager_reply" => todo::mail_item_id(&source),
                "manager_signature" => todo::action_item_id(&source, &summary),
                _ => continue,
            };
            if task_ref != expected_id {
                continue;
            }
            let Some(sequence) = host.mail_inbound_sequence(&run)? else {
                continue;
            };
            if sequence >= sequence_cutoff {
                continue;
            }
            let Some(event) = recovery::inbound(host, sequence).await? else {
                continue;
            };
            let Value::Time(received_at) = &event["received"] else {
                continue;
            };
            if as_text(&event["source"]) != source
                || DateTime::parse_from_rfc3339(received_at)?.timestamp_millis() > received_cutoff
            {
                continue;
            }
            let Some(entity_id) = effects::mail_entity_for_source(&reader, &source)? else {
                continue;
            };
            let excerpt = format!(
                "{} · {}: {}",
                as_text(&event["from_email"]),
                as_text(&event["subject"]),
                as_text(&event["body"])
            )
            .chars()
            .take(800)
            .collect();
            tasks.push(OpenMailTask {
                task_ref,
                kind,
                reason,
                prior_message: PriorMailEvidence {
                    entity_id,
                    source_id: source,
                    received_at: received_at.clone(),
                    excerpt,
                },
            });
            if tasks.len() == 64 {
                break;
            }
        }
        Ok(tasks)
    }
}

#[derive(Clone)]
pub(super) enum Candidate {
    Decision(OpenMailDecision),
    Task(OpenMailTask),
}

impl Candidate {
    fn search_text(&self) -> String {
        match self {
            Self::Decision(row) => format!(
                "{} {}",
                row.question,
                row.prior_messages
                    .first()
                    .map_or("", |m| m.excerpt.as_str())
            ),
            Self::Task(row) => format!("{} {}", row.reason, row.prior_message.excerpt),
        }
        .to_lowercase()
    }
}

pub(super) fn page(
    mut candidates: Vec<Candidate>,
    query: MailDecisionQuery,
) -> std::result::Result<MailDecisionPage, ThinkError> {
    // Search terms only prioritize candidates. Later pages still expose
    // every available request when a reminder uses different wording.
    let terms: Vec<_> = query
        .query
        .split_whitespace()
        .map(str::to_lowercase)
        .collect();
    candidates.sort_by_cached_key(|row| {
        let haystack = row.search_text();
        std::cmp::Reverse(
            terms
                .iter()
                .filter(|t| haystack.contains(t.as_str()))
                .count(),
        )
    });
    let offset = query
        .cursor
        .as_deref()
        .unwrap_or("0")
        .parse::<usize>()
        .map_err(|_| ThinkError::InvalidToolCall)?;
    if offset > candidates.len() {
        return Err(ThinkError::InvalidToolCall);
    }
    let end = (offset + (query.limit as usize).min(6)).min(candidates.len());
    let next_cursor = (end < candidates.len()).then(|| end.to_string());
    let mut decisions = Vec::new();
    let mut tasks = Vec::new();
    for candidate in candidates.into_iter().skip(offset).take(end - offset) {
        match candidate {
            Candidate::Decision(row) => decisions.push(row),
            Candidate::Task(row) => tasks.push(row),
        }
    }
    Ok(MailDecisionPage {
        decisions,
        tasks,
        next_cursor,
    })
}
