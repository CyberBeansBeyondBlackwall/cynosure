use cynosure_contract::channel::{InvocationRef, RunId};

use super::*;
use crate::{
    host::{AttachMailRepeat, MailDecisionRef},
    mail,
};

impl ChatStore {
    pub(crate) fn mail_decision_scope(&self) -> Result<String> {
        let db = self.0.lock().expect("chat database lock");
        Ok(db.query_row(
            "SELECT scope FROM mail_decision_scope WHERE singleton=1",
            [],
            |r| r.get(0),
        )?)
    }

    pub(crate) fn mail_runs(&self, triage_prefix: &str) -> Result<Vec<(RunId, u64)>> {
        let db = self.0.lock().expect("chat database lock");
        let mut stmt = db.prepare(
            "SELECT c.run, route.activation FROM checkpoints c
             LEFT JOIN authored_event_reservation r ON r.run=c.run
             LEFT JOIN authored_event_route route
               ON route.activation=r.activation AND route.plugin=?2 AND route.event=?3
             WHERE substr(c.run,1,length(?1)+1)=?1||':' OR route.activation IS NOT NULL
             ORDER BY c.run",
        )?;
        let mut result = Vec::new();
        for row in stmt.query_map(params![triage_prefix, mail::PLUGIN, mail::RECEIVED], |r| {
            Ok((RunId(r.get(0)?), r.get::<_, Option<i64>>(1)?))
        })? {
            let (run, activation) = row?;
            if let Some(sequence) = event_sequence(triage_prefix, &run, activation) {
                result.push((run, sequence));
            }
        }
        Ok(result)
    }

    pub(crate) fn mail_sequence(&self, triage_prefix: &str, run: &RunId) -> Result<Option<u64>> {
        let db = self.0.lock().expect("chat database lock");
        let activation = db
            .query_row(
                "SELECT r.activation FROM authored_event_reservation r JOIN authored_event_route a
               ON a.activation=r.activation WHERE r.run=?1 AND a.plugin=?2 AND a.event=?3",
                params![run.0, mail::PLUGIN, mail::RECEIVED],
                |r| r.get(0),
            )
            .optional()?;
        Ok(event_sequence(triage_prefix, run, activation))
    }

    // Provenance is earned by a settled retry, never by parsing a manual run ID.
    pub(crate) fn settled_retry(&self) -> Result<Option<(RunId, RunId, u64)>> {
        let db = self.0.lock().expect("chat database lock");
        // Hosts that never installed observed ingestion have no ingestion rows.
        if !db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='mail_ingestion_v1' AND type='table')", [], |r| r.get::<_, bool>(0))? {
            return Ok(None);
        }
        let row = db
            .query_row(
                "SELECT r.original_run,r.run,r.sequence FROM mail_ingestion_recovery_v1 r
             JOIN checkpoints c ON c.run=r.original_run AND c.revision=r.original_revision
             JOIN checkpoints m ON m.run=r.run
             JOIN mail_ingestion_v1 i ON i.source=r.source AND i.fingerprint=r.fingerprint
             WHERE r.settled=1 AND i.status='applied' AND i.plan IS NOT NULL
               AND json_extract(i.owner,'$.run')=r.run",
                [],
                |r| Ok((RunId(r.get(0)?), RunId(r.get(1)?), r.get::<_, i64>(2)?)),
            )
            .optional()?;
        Ok(row
            .map(|(original, run, seq)| u64::try_from(seq).map(|seq| (original, run, seq)))
            .transpose()?)
    }

    pub(crate) fn checkpoint_revision(&self, run: &RunId) -> Result<Option<i64>> {
        checkpoint_revision(&self.0.lock().expect("chat database lock"), run)
    }

    pub(crate) fn mail_ask_sequence(&self, invocation: &InvocationRef) -> Result<Option<u64>> {
        let db = self.0.lock().expect("chat database lock");
        let sequence = db
            .query_row(
                "SELECT sequence FROM messages WHERE plugin='web' AND direction='outbound'
              AND json_extract(payload,'$.kind')='command' AND json_extract(payload,'$.node')='ask'
              AND json_extract(payload,'$.invocation.run')=?1
              AND json_extract(payload,'$.invocation.invocation')=?2 ORDER BY sequence LIMIT 1",
                params![invocation.run.0, invocation.invocation.0],
                |r| r.get::<_, i64>(0),
            )
            .optional()?;
        Ok(sequence.map(u64::try_from).transpose()?)
    }

    pub(crate) fn live_mail_metadata(
        &self,
        exact: &MailDecisionRef,
    ) -> Result<Option<Option<DecisionRepeats>>> {
        let mut db = self.0.lock().expect("chat database lock");
        let tx = db.transaction()?;
        if !live(&tx, exact)? {
            return Ok(None);
        }
        Ok(Some(metadata(&tx, &exact.authority)?))
    }

    /// Remember who asked and when, for the card's wait line. Display only.
    pub(crate) fn record_wait(
        &self,
        authority: &Authority,
        requester: Option<&str>,
        since: i64,
    ) -> Result<()> {
        let db = self.0.lock().expect("chat database lock");
        db.execute(
            "INSERT INTO mail_decision_wait VALUES (?1,?2,?3)
             ON CONFLICT(authority) DO UPDATE SET requester=excluded.requester, since=excluded.since",
            params![serde_json::to_string(authority)?, requester, since],
        )?;
        Ok(())
    }

    /// Sources of the letters that repeated this request, oldest first.
    pub(crate) fn repeat_sources(&self, authority: &Authority) -> Result<Vec<(String, i64)>> {
        let db = self.0.lock().expect("chat database lock");
        let mut stmt = db.prepare(
            "SELECT letter_source, received_at FROM mail_decision_repeat WHERE authority=?1 ORDER BY received_at, letter_source",
        )?;
        let rows = stmt
            .query_map([serde_json::to_string(authority)?], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    pub(crate) fn mail_repeat_replay(
        &self,
        source: &str,
        exact: &MailDecisionRef,
    ) -> Result<Option<AttachMailRepeat>> {
        replay(&self.0.lock().expect("chat database lock"), source, exact)
    }

    pub(crate) fn attach_mail_repeat(
        &self,
        source: &str,
        at: i64,
        exact: &MailDecisionRef,
    ) -> Result<AttachMailRepeat> {
        // IMMEDIATE takes SQLite's writer lock before rechecking both the
        // executor checkpoint and the reply journal. A pending web reply can
        // exist durably before the checkpoint moves. Neither may slip in
        // between this check and committing membership + chat projection.
        self.write(|db| {
            if let Some(outcome) = replay(db, source, exact)? {
                return Ok(outcome);
            }
            if !live(db, exact)? {
                return Ok(AttachMailRepeat::Stale);
            }
            let key = serde_json::to_string(&exact.authority)?;
            db.execute(
                "INSERT INTO mail_decision_repeat VALUES (?1,?2,?3,?4)",
                params![source, key, exact.revision, at],
            )?;
            let binding = db
                .query_row(
                    "SELECT message,page FROM chat_binding WHERE source=?1",
                    [&key],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?;
            if let Some((message, page)) = binding {
                let id = PageId(Uuid::parse_str(&page)?);
                let link = ChatLink {
                    message: MessageId(Uuid::parse_str(&message)?),
                    page: Some(id),
                };
                let mut current = lookup(db, link)?.ok_or("missing repeat presentation")?;
                let page = current.body.page_mut(id).ok_or("missing repeat page")?;
                page.repeats = metadata(db, &exact.authority)?;
                append(db, &current, None)?;
            }
            Ok(AttachMailRepeat::Attached)
        })
    }
}

fn event_sequence(triage_prefix: &str, run: &RunId, activation: Option<i64>) -> Option<u64> {
    // Run IDs for these two durable dispatchers end in the journal position
    // they consumed. Authored runs must also have a matching mail reservation.
    run.0
        .strip_prefix(triage_prefix)
        .and_then(|s| s.strip_prefix(':'))
        .or_else(|| {
            run.0
                .strip_prefix(&format!("{}/", crate::chat::event_reader(activation?)))
        })?
        .parse::<u64>()
        .ok()
        .filter(|seq| *seq != 0)
}

fn checkpoint_revision(db: &Connection, run: &RunId) -> Result<Option<i64>> {
    Ok(db
        .query_row(
            "SELECT revision FROM checkpoints WHERE run=?1",
            [&run.0],
            |r| r.get(0),
        )
        .optional()?)
}

fn live(db: &Connection, exact: &MailDecisionRef) -> Result<bool> {
    let invocation = exact.invocation();
    if checkpoint_revision(db, &invocation.run)? != Some(exact.revision) {
        return Ok(false);
    }
    if matches!(exact.authority, Authority::Ask { .. }) {
        let answered: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE plugin='web' AND direction='inbound'
              AND json_extract(payload,'$.kind')='result'
              AND json_extract(payload,'$.invocation.run')=?1
              AND json_extract(payload,'$.invocation.invocation')=?2)",
            params![invocation.run.0, invocation.invocation.0],
            |row| row.get(0),
        )?;
        return Ok(!answered);
    }
    Ok(true)
}

fn replay(
    db: &Connection,
    source: &str,
    exact: &MailDecisionRef,
) -> Result<Option<AttachMailRepeat>> {
    let key = serde_json::to_string(&exact.authority)?;
    Ok(db.query_row(
        "SELECT authority=?2 AND checkpoint_revision=?3 FROM mail_decision_repeat WHERE letter_source=?1",
        params![source, key, exact.revision], |r| {
            Ok(if r.get::<_, bool>(0)? { AttachMailRepeat::AlreadyAttached } else { AttachMailRepeat::SourceConflict })
        },
    ).optional()?)
}

pub(super) fn metadata(db: &Connection, authority: &Authority) -> Result<Option<DecisionRepeats>> {
    if matches!(authority, Authority::Structure { .. }) {
        return Ok(None);
    }
    Ok(db.query_row(
        "SELECT COUNT(*), MAX(r.received_at), w.requester, w.since FROM mail_decision_repeat r
         LEFT JOIN mail_decision_wait w ON w.authority=r.authority WHERE r.authority=?1 HAVING COUNT(*) > 0",
        [serde_json::to_string(authority)?], |r| Ok(DecisionRepeats {
            count: r.get(0)?, latest_received_at: r.get(1)?, requester: r.get(2)?, since: r.get(3)?,
        }),
    ).optional()?)
}
