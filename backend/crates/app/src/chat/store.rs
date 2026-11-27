mod automation;
pub(crate) mod workflows;

use std::{path::Path, sync::Mutex, time::Duration};

use cynosure_contract::chat::*;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior::Immediate, params};
use uuid::Uuid;

use super::Authority;
use crate::Result;

/// One journal per provisioned user database. The latest version of each
/// message is projected from its journal; nothing restores from process state.
pub struct ChatStore(Mutex<Connection>);

impl ChatStore {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(include_str!("schema.sql"))?;
        Ok(Self(Mutex::new(db)))
    }

    pub(crate) fn install_authored_event_guard(&self) -> Result<()> {
        self.0
            .lock()
            .expect("chat database lock")
            .execute_batch(include_str!("authored-event-guard.sql"))?;
        Ok(())
    }

    fn write<T>(&self, f: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T>) -> Result<T> {
        let mut db = self.0.lock().expect("chat database lock");
        let tx = db.transaction_with_behavior(Immediate)?;
        let result = f(&tx)?;
        tx.commit()?;
        Ok(result)
    }

    pub fn history(&self, before: Option<i64>, limit: u32) -> Result<ChatHistory> {
        let mut db = self.0.lock().expect("chat database lock");
        let tx = db.transaction()?;
        let cursor: i64 = tx.query_row("SELECT COALESCE(MAX(seq),0) FROM chat_event", [], |r| {
            r.get(0)
        })?;
        let pending_count = count(&tx)?;
        let mut messages = messages(
            &tx,
            "SELECT message FROM chat_current WHERE position < ?1 ORDER BY position DESC LIMIT ?2",
            before.unwrap_or(i64::MAX),
            limit.saturating_add(1),
        )?;
        let next_before = if messages.len() > limit as usize {
            messages.truncate(limit as usize);
            messages.last().map(|m| m.position.clone())
        } else {
            None
        };
        messages.reverse();
        Ok(ChatHistory {
            messages,
            next_before,
            cursor: cursor.to_string(),
            pending_count,
        })
    }

    /// Ordered durable replay for SSE and notification consumers.
    pub fn changes(&self, after: i64, limit: u32) -> Result<Vec<ChatChange>> {
        let db = self.0.lock().expect("chat database lock");
        let mut stmt = db.prepare("SELECT seq,position,message,notification,pending_total FROM chat_event WHERE seq > ?1 ORDER BY seq LIMIT ?2")?;
        let mut rows = stmt.query(params![after, limit])?;
        let mut result = Vec::new();
        while let Some(row) = rows.next()? {
            let seq: i64 = row.get(0)?;
            result.push(ChatChange {
                sequence: seq.to_string(),
                created: seq == row.get::<_, i64>(1)?,
                message: serde_json::from_str(&row.get::<_, String>(2)?)?,
                notification: row
                    .get::<_, Option<String>>(3)?
                    .map(|s| serde_json::from_str(&s))
                    .transpose()?,
                pending_count: row.get(4)?,
            });
        }
        Ok(result)
    }

    pub fn get(&self, target: ChatLink) -> Result<Option<ChatMessage>> {
        lookup(&self.0.lock().expect("chat database lock"), target)
    }

    pub(crate) fn send(&self, at: i64, send: ChatSend) -> Result<Option<ChatMessage>> {
        self.write(|db| {
            if let Some(target) = send.reply_to
                && lookup(db, target)?.is_none()
            {
                return Ok(None);
            }
            let body = ChatBody::User {
                text: send.text,
                read_by_assistant: false,
                reaction: None,
            };
            Ok(Some(insert(db, at, body, send.reply_to, None)?))
        })
    }

    pub(crate) fn read(&self, id: MessageId) -> Result<Option<ChatMessage>> {
        self.update(id, |m| {
            if !matches!(m.body, ChatBody::User { .. }) && !m.read_by_user {
                m.read_by_user = true;
                true
            } else {
                false
            }
        })
    }

    /// Unacknowledged messages remain available across restart. Single agent
    /// consumer; do not acknowledge before durably recording its work.
    pub fn unread_user_messages(&self, limit: u32) -> Result<Vec<ChatMessage>> {
        let db = self.0.lock().expect("chat database lock");
        messages(
            &db,
            "SELECT message FROM chat_current WHERE position > ?1 AND json_extract(message,'$.body.kind') = 'user' AND json_extract(message,'$.body.read_by_assistant') = 0 ORDER BY position LIMIT ?2",
            0,
            limit,
        )
    }

    pub(super) fn next_reply(&self) -> Result<Option<ChatMessage>> {
        let db = self.0.lock().expect("chat database lock");
        next_reply(&db)
    }

    pub(super) fn comment_ready(&self, id: MessageId) -> Result<bool> {
        let db = self.0.lock().expect("chat database lock");
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_reply_comment WHERE message=?1)",
            [id.0.to_string()],
            |r| r.get(0),
        )?)
    }

    // Persist the model's chosen route before calling the separate web
    // journal. A restart must not ask the model to choose a different answer.
    pub(super) fn stage_comment(&self, id: MessageId) -> Result<()> {
        self.write(|db| {
            if next_reply(db)?.is_some_and(|m| m.id == id) {
                db.execute(
                    "INSERT OR IGNORE INTO chat_reply_comment VALUES (1,?1)",
                    [id.0.to_string()],
                )?;
            }
            Ok(())
        })
    }

    /// Reply, read receipt and watermark advance as one journal commit.
    pub(super) fn finish_reply(
        &self,
        id: MessageId,
        at: i64,
        reaction: Option<String>,
        output: Option<ChatBody>,
    ) -> Result<()> {
        self.write(|db| {
            let Some(mut user) = next_reply(db)?.filter(|m| m.id == id) else {
                return Ok(());
            };
            if let Some(body) = output {
                insert(
                    db,
                    at,
                    body,
                    Some(ChatLink {
                        message: id,
                        page: None,
                    }),
                    None,
                )?;
            }
            if let ChatBody::User {
                read_by_assistant,
                reaction: mark,
                ..
            } = &mut user.body
            {
                *read_by_assistant = true;
                *mark = reaction;
                append(db, &user, None)?;
            }
            db.execute(
                "DELETE FROM chat_reply_comment WHERE message=?1",
                [id.0.to_string()],
            )?;
            db.execute(
                "INSERT OR REPLACE INTO chat_reply_cursor VALUES (1, ?1)",
                [user.position.parse::<i64>()?],
            )?;
            Ok(())
        })
    }

    /// Resolve the exact version visible when the user replied, not a later
    /// revision that happens to reuse the same message and page IDs.
    pub(super) fn reply_snapshot(
        &self,
        target: ChatLink,
        before: i64,
    ) -> Result<Option<ChatMessage>> {
        let db = self.0.lock().expect("chat database lock");
        let msg = db
            .query_row(
                "SELECT message FROM chat_event WHERE id=?1 AND seq<?2 ORDER BY seq DESC LIMIT 1",
                params![target.message.0.to_string(), before],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        Ok(msg.map(|s| serde_json::from_str(&s)).transpose()?)
    }

    /// Persist the assistant's receipt and optional reaction together.
    pub fn consume_user_message(
        &self,
        id: MessageId,
        mark: Option<String>,
    ) -> Result<Option<ChatMessage>> {
        self.update(id, |m| {
            if let ChatBody::User {
                read_by_assistant,
                reaction,
                ..
            } = &mut m.body
                && (!*read_by_assistant || mark.is_some() && *reaction != mark)
            {
                *read_by_assistant = true;
                if mark.is_some() {
                    *reaction = mark;
                }
                return true;
            }
            false
        })
    }

    /// Trusted producer identity is scoped by caller. Replaying it returns
    /// the existing message instead of publishing or notifying again.
    pub(crate) fn publish(
        &self,
        key: &str,
        at: i64,
        body: ChatBody,
        notification: Option<String>,
        pages: &[(Authority, DecisionPage)],
    ) -> Result<ChatMessage> {
        self.publish_linked(key, at, body, notification, (pages, &[]))
    }

    pub(crate) fn publish_linked(
        &self,
        key: &str,
        at: i64,
        body: ChatBody,
        notification: Option<String>,
        (pages, rule_items): (&[(Authority, DecisionPage)], &[i32]),
    ) -> Result<ChatMessage> {
        self.write(|db| {
            if let Some(id) = db
                .query_row(
                    "SELECT message FROM chat_publication WHERE source=?1",
                    [key],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                return lookup(
                    db,
                    ChatLink {
                        message: MessageId(Uuid::parse_str(&id)?),
                        page: None,
                    },
                )?
                .ok_or_else(|| "missing published chat message".into());
            }
            let message = insert(db, at, body, None, notification)?;
            for &item in rule_items {
                automation::link_rule(db, message.id, item)?;
            }
            db.execute(
                "INSERT INTO chat_publication VALUES (?1,?2)",
                params![key, message.id.0.to_string()],
            )?;
            for (authority, page) in pages {
                bind(
                    db,
                    ChatLink {
                        message: message.id,
                        page: Some(page.id),
                    },
                    authority,
                )?;
            }
            Ok(message)
        })
    }

    pub(crate) fn published(&self, key: &str) -> Result<bool> {
        let db = self.0.lock().expect("chat database lock");
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_publication WHERE source=?1)",
            [key],
            |r| r.get(0),
        )?)
    }

    pub(crate) fn authorities(&self) -> Result<Vec<(ChatLink, Authority, DecisionState)>> {
        let db = self.0.lock().expect("chat database lock");
        let mut stmt = db.prepare("SELECT b.message,b.page,b.source,c.message FROM chat_binding b JOIN chat_current c ON b.message=c.id ORDER BY c.position,b.rowid")?;
        let mut rows = stmt.query([])?;
        let mut out = vec![];
        while let Some(r) = rows.next()? {
            let message: ChatMessage = serde_json::from_str(&r.get::<_, String>(3)?)?;
            let id = PageId(Uuid::parse_str(&r.get::<_, String>(1)?)?);
            let page = message
                .body
                .pages()
                .iter()
                .find(|p| p.id == id)
                .ok_or("missing bound page")?;
            out.push((
                ChatLink {
                    message: message.id,
                    page: Some(id),
                },
                serde_json::from_str(&r.get::<_, String>(2)?)?,
                page.state,
            ));
        }
        Ok(out)
    }

    pub(crate) fn transition(
        &self,
        link: ChatLink,
        old: &Authority,
        state: DecisionState,
        replacement: Option<(Authority, DecisionCard)>,
        reversal: Option<i64>,
    ) -> Result<()> {
        self.write(|db| {
            let id = link.page.ok_or("expected page")?;
            let source: String = db.query_row(
                "SELECT source FROM chat_binding WHERE page=?1",
                [id.0.to_string()],
                |r| r.get(0),
            )?;
            if source != serde_json::to_string(old)? {
                return Ok(());
            }
            let Some(mut m) = lookup(db, link)? else {
                return Err("missing decision".into());
            };
            let p = m.body.page_mut(id).ok_or("missing page")?;
            if p.state == state
                && replacement.is_none()
                && p.undoable == reversal.is_some()
                && reversal == reversal_at(db, id)?
            {
                return Ok(());
            }
            p.revision = p.revision.checked_add(1).ok_or("chat revision overflow")?;
            p.state = state;
            p.undoable = reversal.is_some();
            db.execute(
                "UPDATE chat_binding SET reversal=?1 WHERE page=?2",
                params![reversal, id.0.to_string()],
            )?;
            if let Some((next, card)) = replacement {
                if let Some(draft) = p.card.draft.take() {
                    p.previous_drafts.push(draft);
                }
                p.card = card;
                db.execute(
                    "UPDATE chat_binding SET source=?1 WHERE page=?2",
                    params![serde_json::to_string(&next)?, id.0.to_string()],
                )?;
                db.execute(
                    "INSERT INTO chat_seen_authority VALUES (?1)",
                    [serde_json::to_string(&next)?],
                )?;
            }
            append(db, &m, None)?;
            Ok(())
        })
    }

    pub(crate) fn reversal(&self, id: PageId) -> Result<Option<i64>> {
        reversal_at(&self.0.lock().expect("chat database lock"), id)
    }

    pub(crate) fn seen(&self, source: &Authority) -> Result<bool> {
        let db = self.0.lock().expect("chat database lock");
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_seen_authority WHERE source=?1)",
            [serde_json::to_string(source)?],
            |r| r.get(0),
        )?)
    }

    fn update(
        &self,
        id: MessageId,
        f: impl FnOnce(&mut ChatMessage) -> bool,
    ) -> Result<Option<ChatMessage>> {
        self.write(|db| {
            let Some(mut m) = lookup(
                db,
                ChatLink {
                    message: id,
                    page: None,
                },
            )?
            else {
                return Ok(None);
            };
            if f(&mut m) {
                append(db, &m, None)?;
            }
            Ok(Some(m))
        })
    }
}

fn next_reply(db: &Connection) -> Result<Option<ChatMessage>> {
    let cursor: i64 = db
        .query_row(
            "SELECT position FROM chat_reply_cursor WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    Ok(messages(db,
        "SELECT message FROM chat_current WHERE position > ?1 AND json_extract(message,'$.body.kind') = 'user' AND json_extract(message,'$.body.read_by_assistant') = 0 ORDER BY position LIMIT ?2",
        cursor, 1,
    )?.pop())
}

fn bind(db: &Connection, link: ChatLink, source: &Authority) -> Result<()> {
    let source = serde_json::to_string(source)?;
    db.execute("INSERT INTO chat_seen_authority VALUES (?1)", [&source])?;
    db.execute(
        "INSERT INTO chat_binding(page,message,source) VALUES (?1,?2,?3)",
        params![
            link.page.ok_or("missing page ID")?.0.to_string(),
            link.message.0.to_string(),
            source
        ],
    )?;
    Ok(())
}

fn lookup(db: &Connection, link: ChatLink) -> Result<Option<ChatMessage>> {
    let data = db
        .query_row(
            "SELECT message FROM chat_current WHERE id=?1",
            [link.message.0.to_string()],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    let msg: Option<ChatMessage> = data.map(|s| serde_json::from_str(&s)).transpose()?;
    Ok(msg.filter(|m| {
        link.page
            .is_none_or(|id| m.body.pages().iter().any(|p| p.id == id))
    }))
}

fn messages(db: &Connection, sql: &str, position: i64, limit: u32) -> Result<Vec<ChatMessage>> {
    let mut stmt = db.prepare(sql)?;
    stmt.query_map(params![position, limit], |r| r.get::<_, String>(0))?
        .map(|s| Ok(serde_json::from_str(&s?)?))
        .collect()
}

fn count(db: &Connection) -> Result<u32> {
    Ok(db.query_row(
        "SELECT COALESCE(SUM(pending),0) FROM chat_current",
        [],
        |r| r.get(0),
    )?)
}

fn insert(
    db: &Connection,
    at: i64,
    body: ChatBody,
    reply_to: Option<ChatLink>,
    notification: Option<String>,
) -> Result<ChatMessage> {
    let position: i64 = db.query_row("SELECT COALESCE(MAX(seq),0)+1 FROM chat_event", [], |r| {
        r.get(0)
    })?;
    let m = ChatMessage {
        id: MessageId(Uuid::new_v4()),
        position: position.to_string(),
        at_ms: at.to_string(),
        read_by_user: matches!(body, ChatBody::User { .. }),
        reply_to,
        body,
    };
    let notification = notification.map(|text| ChatNotification {
        text,
        target: ChatLink {
            message: m.id,
            page: m.body.pages().first().map(|p| p.id),
        },
    });
    append(db, &m, notification)?;
    Ok(m)
}

fn append(db: &Connection, m: &ChatMessage, notification: Option<ChatNotification>) -> Result<()> {
    let id = m.id.0.to_string();
    let previous: u32 = db
        .query_row("SELECT pending FROM chat_current WHERE id=?1", [&id], |r| {
            r.get(0)
        })
        .optional()?
        .unwrap_or(0);
    let pending: u32 = m
        .body
        .pages()
        .iter()
        .filter(|p| p.state == DecisionState::Pending)
        .count()
        .try_into()?;
    let total = count(db)? - previous + pending;
    db.execute("INSERT INTO chat_event(id,position,message,notification,pending,pending_total) VALUES (?1,?2,?3,?4,?5,?6)", params![id,m.position.parse::<i64>()?,serde_json::to_string(m)?,notification.map(|n| serde_json::to_string(&n)).transpose()?,pending,total])?;
    Ok(())
}

fn reversal_at(db: &Connection, id: PageId) -> Result<Option<i64>> {
    Ok(db
        .query_row(
            "SELECT reversal FROM chat_binding WHERE page=?1",
            [id.0.to_string()],
            |r| r.get(0),
        )
        .optional()?
        .flatten())
}
