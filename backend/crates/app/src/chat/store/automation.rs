use cynosure_contract::chat::{ChatBody, MessageId};
use rusqlite::{Connection, OptionalExtension, params};

use super::{ChatStore, insert};
use crate::{
    Result,
    automation::{AutomationCase, AutomationMode, AutomationRule},
};

fn rule(db: &Connection) -> Result<Option<AutomationRule>> {
    let row = db
        .query_row(
            "SELECT mode, revision, changed_at_ms FROM chat_automation_rule WHERE case_id=?1",
            [AutomationCase::ID],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()?;
    row.map(|(mode, revision, at)| -> Result<_> {
        Ok(AutomationRule {
            case: AutomationCase::LocalDeadlineReminder,
            label: AutomationCase::LABEL.into(),
            mode: serde_json::from_str(&mode)?,
            revision: revision.to_string(),
            changed_at_ms: at.to_string(),
        })
    })
    .transpose()
}

impl ChatStore {
    pub(crate) fn automation_rule(&self) -> Result<Option<AutomationRule>> {
        rule(&self.0.lock().expect("chat database lock"))
    }

    pub(crate) fn set_automation(
        &self,
        expected: Option<&str>,
        mode: AutomationMode,
        at: i64,
    ) -> Result<Option<AutomationRule>> {
        self.write(|db| {
            let current = rule(db)?;
            if expected != current.as_ref().map(|r| r.revision.as_str()) { return Ok(None); }
            if current.as_ref().is_some_and(|r| r.mode == mode) { return Ok(current); }
            let mode_json = serde_json::to_string(&mode)?;
            db.execute("INSERT INTO chat_automation_rule VALUES (?1, ?2, 1, ?3)
                ON CONFLICT(case_id) DO UPDATE SET mode=excluded.mode, revision=revision+1, changed_at_ms=excluded.changed_at_ms",
                params![AutomationCase::ID, mode_json, at])?;
            let mode_text = match mode { AutomationMode::Auto => "записывать в историю без вопроса", AutomationMode::Ask => "сначала спрашивать" };
            let message = insert(db, at, ChatBody::Service { text: cynosure_contract::chat::plain(format!("Правило изменено: {} — {mode_text}.", AutomationCase::LABEL)) }, None, None)?;
            link_rule(db, message.id, -1)?;
            rule(db)
        })
    }

    pub(crate) fn automation_links(&self, message: MessageId) -> Result<Vec<i32>> {
        let db = self.0.lock().expect("chat database lock");
        let mut query = db.prepare(
            "SELECT item FROM chat_automation_link WHERE message=?1 AND case_id=?2 ORDER BY item",
        )?;
        Ok(query
            .query_map(params![message.0.to_string(), AutomationCase::ID], |r| {
                r.get(0)
            })?
            .collect::<std::result::Result<_, _>>()?)
    }

    pub(crate) fn stage_automation(&self, id: &str, pending: &str) -> Result<String> {
        self.write(|db| {
            db.execute(
                "INSERT OR IGNORE INTO chat_automation_outbox VALUES (?1, ?2)",
                params![id, pending],
            )?;
            Ok(db.query_row(
                "SELECT pending FROM chat_automation_outbox WHERE id=?1",
                [id],
                |r| r.get(0),
            )?)
        })
    }

    pub(crate) fn pending_automation(&self) -> Result<Vec<String>> {
        let db = self.0.lock().expect("chat database lock");
        let mut query = db.prepare("SELECT pending FROM chat_automation_outbox ORDER BY rowid")?;
        Ok(query
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?)
    }

    pub(crate) fn finish_automation(&self, id: &str) -> Result<()> {
        self.write(|db| {
            db.execute("DELETE FROM chat_automation_outbox WHERE id=?1", [id])?;
            Ok(())
        })
    }
}

pub(super) fn link_rule(db: &Connection, message: MessageId, item: i32) -> Result<()> {
    db.execute(
        "INSERT INTO chat_automation_link VALUES (?1, ?2, ?3)",
        params![message.0.to_string(), item, AutomationCase::ID],
    )?;
    Ok(())
}
