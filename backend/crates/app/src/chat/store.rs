mod automation;
mod mail_decisions;
#[cfg(unix)]
mod preferences;
pub(crate) mod workflows;

use std::{path::Path, sync::Mutex, time::Duration};

use cynosure_contract::chat::*;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior::Immediate, params};
use uuid::Uuid;

use super::{Authority, MissedNotice, missed_notice};
use crate::{Result, assistant_work::AssistantWork};

/// One journal per provisioned user database. The latest version of each
/// message is projected from its journal; nothing restores from process state.
pub struct ChatStore(Mutex<Connection>, bool);

pub(crate) type ActionReceipt = (String, u16, Option<String>, Vec<u8>, bool);

impl ChatStore {
    pub(crate) fn action_receipt(&self, id: &str) -> Result<Option<ActionReceipt>> {
        let db = self.0.lock().expect("chat database lock");
        Ok(db.query_row(
            "SELECT fingerprint, status, content_type, body, reported FROM web_action_receipt WHERE id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        ).optional()?)
    }

    pub(crate) fn record_action(
        &self,
        id: &str,
        fingerprint: &str,
        status: u16,
        content_type: Option<&str>,
        body: &[u8],
        notice: Option<(i64, &'static str, Option<ChatLink>)>,
    ) -> Result<()> {
        self.write(|db| {
            if let Some((at, text, target)) = notice {
                self.insert(
                    db,
                    at,
                    ChatBody::Service { text: plain(text) },
                    target,
                    None,
                )?;
            }
            db.execute(
                "INSERT INTO web_action_receipt VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    id,
                    fingerprint,
                    status,
                    content_type,
                    body,
                    notice.is_some()
                ],
            )?;
            Ok(())
        })
    }

    pub(crate) fn missed_action_reported(&self, target: ChatPageRevision) -> Result<bool> {
        let db = self.0.lock().expect("chat database lock");
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_missed_action WHERE page=?1 AND revision=?2)",
            params![target.page.0.to_string(), target.revision],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn publish_missed_actions(
        &self,
        at: i64,
        notices: &[(ChatPageRevision, MissedNotice)],
    ) -> Result<Option<ChatMessage>> {
        if notices.is_empty() {
            return Ok(None);
        }
        self.write(|db| {
            let mut fresh = Vec::new();
            for (target, text) in notices {
                if db.execute(
                    "INSERT INTO chat_missed_action(page, revision) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
                    params![target.page.0.to_string(), target.revision],
                )? == 1
                {
                    fresh.push((target, text));
                }
            }
            if fresh.is_empty() {
                return Ok(None);
            }
            let reply_to = match fresh.as_slice() {
                [(target, _)] => Some(ChatLink {
                    message: target.message,
                    page: Some(target.page),
                }),
                _ => None,
            };
            // Keep historical text-only minutes readable. New notices can
            // be rendered again from their individual actions after a restart.
            let key = format!("missed-actions-v2/{}", at.div_euclid(60_000));
            let existing: Option<String> = db
                .query_row(
                    "SELECT message FROM chat_publication WHERE source=?1",
                    [&key],
                    |row| row.get(0),
                )
                .optional()?;
            let (mut message, existing, offset) = if let Some(id) = existing {
                let link = ChatLink {
                    message: MessageId(Uuid::parse_str(&id)?),
                    page: None,
                };
                let message = lookup(db, link)?.ok_or("missing delay notice")?;
                let offset: i64 = db.query_row(
                    "SELECT count(*) FROM chat_missed_action_detail WHERE notice=?1",
                    [&id],
                    |row| row.get(0),
                )?;
                (message, true, offset)
            } else {
                let notices = fresh.iter().map(|(_, notice)| *notice).collect::<Vec<_>>();
                let message = self.insert(db, at, ChatBody::Service { text: plain(missed_notice::render(&notices)) }, reply_to, None)?;
                db.execute(
                    "INSERT INTO chat_publication VALUES (?1,?2)",
                    params![key, message.id.0.to_string()],
                )?;
                (message, false, 0)
            };
            let notice = message.id.0.to_string();
            for (index, (target, detail)) in (offset..).zip(&fresh) {
                db.execute(
                    "UPDATE chat_missed_action SET notice=?3, line_index=?4 WHERE page=?1 AND revision=?2",
                    params![target.page.0.to_string(), target.revision, notice, index],
                )?;
                db.execute(
                    "INSERT INTO chat_missed_action_detail VALUES (?1,?2,?3)",
                    params![notice, index, serde_json::to_string(detail)?],
                )?;
            }
            if existing {
                message.reply_to = None;
                message.read_by_user = false;
                message.body = ChatBody::Service { text: plain(render_missed(db, &notice)?) };
                append(db, &message, None)?;
            }
            Ok(Some(message))
        })
    }

    pub(crate) fn update_missed_action(
        &self,
        target: ChatPageRevision,
        detail: &MissedNotice,
    ) -> Result<bool> {
        self.write(|db| {
            let row = db.query_row(
                "SELECT notice,line_index FROM chat_missed_action WHERE page=?1 AND revision=?2",
                params![target.page.0.to_string(), target.revision],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            ).optional()?;
            let Some((notice, index)) = row else {
                return Ok(false);
            };
            let link = ChatLink {
                message: MessageId(Uuid::parse_str(&notice)?),
                page: None,
            };
            let mut message = lookup(db, link)?.ok_or("missing delay notice")?;
            let updated = db.execute(
                "UPDATE chat_missed_action_detail SET detail=?3 WHERE notice=?1 AND line_index=?2",
                params![notice, index, serde_json::to_string(detail)?],
            )?;
            if updated != 0 {
                let body = ChatBody::Service {
                    text: plain(render_missed(db, &notice)?),
                };
                if body != message.body {
                    message.body = body;
                    message.read_by_user = false;
                    append(db, &message, None)?;
                }
                return Ok(true);
            }

            let joined = delay_notice_text(&mut message)?;
            let mut lines: Vec<_> = joined.split('\n').collect();
            let replacement = detail.single();
            let line = lines
                .get_mut(usize::try_from(index)?)
                .ok_or("missing delay notice line")?;
            if *line != replacement {
                *line = replacement;
                *joined = lines.join("\n");
                message.read_by_user = false;
                append(db, &message, None)?;
            }
            Ok(true)
        })
    }

    pub(super) fn execution_plan(&self, authority: &Authority) -> Result<Option<(u32, i64)>> {
        let db = self.0.lock().expect("chat database lock");
        Ok(db
            .query_row(
                "SELECT revision, due_ms FROM chat_execution_plan WHERE authority=?1",
                [serde_json::to_string(authority)?],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }

    pub(crate) fn open(path: &Path) -> Result<Self> {
        Self::open_with_ids(path, false)
    }

    pub(crate) fn open_with_ids(path: &Path, stable: bool) -> Result<Self> {
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(include_str!("schema.sql"))?;
        let scope = stable.then(|| {
            crate::demo_starters::stable_id("mail-decision-scope", "")
                .simple()
                .to_string()
        });
        db.execute(
            "INSERT OR IGNORE INTO mail_decision_scope VALUES (1, coalesce(?1, lower(hex(randomblob(16)))))",
            [scope],
        )?;
        Ok(Self(Mutex::new(db), stable))
    }

    fn insert(
        &self,
        db: &Connection,
        at: i64,
        body: ChatBody,
        reply_to: Option<ChatLink>,
        notification: Option<String>,
    ) -> Result<ChatMessage> {
        insert(db, at, body, reply_to, notification, self.1)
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

    pub(crate) fn assistant_name(&self) -> Result<String> {
        let db = self.0.lock().expect("chat database lock");
        let name = db
            .query_row(
                "SELECT name FROM assistant_settings WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(name.unwrap_or_else(|| "Сайя".into()))
    }

    pub(crate) fn set_assistant_name(&self, name: &str) -> Result<()> {
        self.write(|db| {
            db.execute(
                "INSERT INTO assistant_settings VALUES (1,?1)
                 ON CONFLICT(singleton) DO UPDATE SET name=excluded.name",
                [name],
            )?;
            Ok(())
        })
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

    /// For page links, return the message that currently holds the page.
    pub fn get(&self, target: ChatLink) -> Result<Option<ChatMessage>> {
        let mut db = self.0.lock().expect("chat database lock");
        let tx = db.transaction()?;
        lookup(&tx, follow_page(&tx, target, i64::MAX)?)
    }

    pub(crate) fn send(&self, at: i64, send: ChatSend) -> Result<Option<ChatMessage>> {
        self.send_with_key(at, send, None, "")
    }

    pub(crate) fn send_with_key(
        &self,
        at: i64,
        send: ChatSend,
        key: Option<Uuid>,
        actor: &str,
    ) -> Result<Option<ChatMessage>> {
        self.write(|db| {
            if let Some(message) = sent(db, key)? {
                return Ok(Some(message));
            }
            if let Some(target) = send.reply_to
                && lookup(db, follow_page(db, target, i64::MAX)?)?.is_none()
            {
                return Ok(None);
            }
            let edit = send
                .scenario_revision
                .as_deref()
                .map(str::parse::<i64>)
                .transpose()?;
            if let Some(revision) = edit
                && !workflows::current_scenario_revision(db, actor, revision)?
            {
                return Err(crate::authored_workflows::WorkflowError::Stale.into());
            }
            let command = (send.reply_to.is_none() && edit.is_none())
                .then(|| {
                    crate::todo::command(&send.text).or_else(|| match send.text.trim() {
                        "/сценарии" => Some("Сценарии"),
                        "/решения" => Some("Решения"),
                        _ => None,
                    })
                })
                .flatten();
            let body = ChatBody::User {
                text: send.text,
                read_by_assistant: command.is_some(),
                reaction: None,
            };
            let user = self.insert(db, at, body, send.reply_to, None)?;
            if let Some(revision) = edit {
                db.execute(
                    "INSERT INTO chat_workflow_edit VALUES (?1,?2)",
                    params![user.id.0.to_string(), revision],
                )?;
            }
            if let Some(title) = command {
                self.insert(
                    db,
                    at,
                    ChatBody::Service { text: plain(title) },
                    Some(ChatLink {
                        message: user.id,
                        page: None,
                    }),
                    None,
                )?;
            }
            remember_send(db, key, user.id)?;
            Ok(Some(user))
        })
    }

    /// Like the to-do commands, this is a linked service reply rather than
    /// a turn for the model. The typed report commits with both chat rows.
    pub(crate) fn send_assistant_work(
        &self,
        at: i64,
        text: String,
        report: AssistantWork,
        key: Option<Uuid>,
    ) -> Result<ChatMessage> {
        self.write(|db| {
            if let Some(message) = sent(db, key)? {
                return Ok(message);
            }
            let user = self.insert(
                db,
                at,
                ChatBody::User {
                    text,
                    read_by_assistant: true,
                    reaction: None,
                },
                None,
                None,
            )?;
            let result = self.insert(
                db,
                at,
                ChatBody::Service {
                    text: plain("Работа ассистента"),
                },
                Some(ChatLink {
                    message: user.id,
                    page: None,
                }),
                None,
            )?;
            db.execute(
                "INSERT INTO chat_assistant_work (message, report) VALUES (?1, ?2)",
                params![result.id.0.to_string(), serde_json::to_string(&report)?],
            )?;
            remember_send(db, key, user.id)?;
            Ok(user)
        })
    }

    /// The newest morning summary in chat, if one was published.
    pub(crate) fn latest_morning(&self) -> Result<Option<ChatMessage>> {
        let db = self.0.lock().expect("chat database lock");
        let message: Option<String> = db
            .query_row(
                "SELECT message FROM chat_current WHERE json_extract(message,'$.body.kind')='morning'
                 ORDER BY position DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(message.map(|m| serde_json::from_str(&m)).transpose()?)
    }

    pub(crate) fn assistant_work(&self, id: MessageId) -> Result<Option<AssistantWork>> {
        let db = self.0.lock().expect("chat database lock");
        let report: Option<String> = db
            .query_row(
                "SELECT report FROM chat_assistant_work WHERE message=?1",
                [id.0.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(report
            .map(|report| serde_json::from_str(&report))
            .transpose()?)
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
                self.insert(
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
        let mut db = self.0.lock().expect("chat database lock");
        let tx = db.transaction()?;
        snapshot_at(&tx, target, before)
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
        self.publish_linked(
            key,
            at,
            body,
            notification,
            (pages, &[]),
            &Default::default(),
        )
    }

    pub(crate) fn publish_linked(
        &self,
        key: &str,
        at: i64,
        mut body: ChatBody,
        notification: Option<String>,
        (pages, rule_items): (&[(Authority, DecisionPage)], &[i32]),
        cards: &std::collections::HashMap<PageId, crate::triage::mail_card::MailCard>,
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
            let mut moved = vec![];
            if let ChatBody::Morning {
                pages: morning,
                summary,
                ..
            } = &mut body
            {
                moved = collect_pending(db, morning)?;
                if let Some(summary) = summary {
                    // The agent's order; pages it did not see keep theirs, after.
                    let rank = |p: &DecisionPage| {
                        let id = p.id.0.to_string();
                        summary
                            .decisions
                            .iter()
                            .position(|d| *d == id)
                            .unwrap_or(usize::MAX)
                    };
                    morning.sort_by_key(rank);
                }
                // Carried pages keep the repeat line they were published with;
                // refresh it so the wait reads as of this morning.
                for page in morning.iter_mut() {
                    if page.requester_plural.is_none()
                        && let Some(card) = cards.get(&page.id)
                    {
                        card.apply(page);
                    }
                    let source = db
                        .query_row(
                            "SELECT source FROM chat_binding WHERE page=?1",
                            [page.id.0.to_string()],
                            |r| r.get::<_, String>(0),
                        )
                        .optional()?;
                    if let Some(source) = source {
                        page.repeats =
                            mail_decisions::metadata(db, &serde_json::from_str(&source)?)?;
                    }
                }
            }
            for (authority, page) in pages {
                if let Some(projected) = body.page_mut(page.id) {
                    projected.repeats = mail_decisions::metadata(db, authority)?;
                }
            }
            let message = self.insert(db, at, body, None, notification)?;
            for (origin, page) in moved {
                db.execute(
                    "INSERT INTO chat_page_move VALUES (?1,?2,?3,?4)",
                    params![
                        origin,
                        page.0.to_string(),
                        message.id.0.to_string(),
                        message.position.parse::<i64>()?
                    ],
                )?;
                let destination = message.id.0.to_string();
                let page = page.0.to_string();
                db.execute(
                    "UPDATE chat_binding SET message=?1 WHERE page=?2 AND message=?3",
                    params![destination, page, origin],
                )?;
                db.execute(
                    "UPDATE authored_proposal SET message=?1 WHERE page=?2 AND message=?3",
                    params![destination, page, origin],
                )?;
            }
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

    pub(crate) fn publication_time(&self, key: &str) -> Result<Option<i64>> {
        let db = self.0.lock().expect("chat database lock");
        let at: Option<String> = db
            .query_row(
                "SELECT json_extract(e.message, '$.at_ms') FROM chat_publication p
             JOIN chat_event e ON e.id=p.message AND e.position=e.seq WHERE p.source=?1",
                [key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(at.map(|at| at.parse()).transpose()?)
    }

    /// Pending pages already in chat, in the order a morning would carry them.
    pub(crate) fn pending_pages(&self) -> Result<Vec<DecisionPage>> {
        let db = self.0.lock().expect("chat database lock");
        let mut stmt =
            db.prepare("SELECT message FROM chat_current WHERE pending > 0 ORDER BY position")?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut pages = vec![];
        for json in rows {
            let message: ChatMessage = serde_json::from_str(&json)?;
            pages.extend(
                message
                    .body
                    .pages()
                    .iter()
                    .filter(|p| p.state == DecisionState::Pending)
                    .cloned(),
            );
        }
        Ok(pages)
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
        self.transition_timed(link, old, state, replacement, reversal, (None, None))
    }

    pub(crate) fn transition_timed(
        &self,
        link: ChatLink,
        old: &Authority,
        state: DecisionState,
        replacement: Option<(Authority, DecisionCard)>,
        reversal: Option<i64>,
        (change_until, receipt): (Option<i64>, Option<DecisionReceipt>),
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
            if replacement.is_some() {
                db.execute(
                    "DELETE FROM chat_execution_plan WHERE authority=?1",
                    [&source],
                )?;
            } else if matches!(old, Authority::Approval(_))
                && let Some(due) = change_until
                    .filter(|_| state == DecisionState::Approved)
                    .or_else(|| {
                        p.change_until
                            .filter(|_| p.state == DecisionState::Approved)
                    })
            {
                let revision = if p.state == DecisionState::Approved {
                    p.revision.saturating_sub(1)
                } else {
                    p.revision
                };
                db.execute(
                    "INSERT INTO chat_execution_plan VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING",
                    params![source, revision, due],
                )?;
            }
            if p.state == state
                && p.change_until == change_until
                && p.receipt == receipt
                && replacement.is_none()
                && p.undoable == reversal.is_some()
                && reversal == reversal_at(db, id)?
            {
                return Ok(());
            }
            p.revision = p.revision.checked_add(1).ok_or("chat revision overflow")?;
            p.state = state;
            p.change_until = change_until;
            p.receipt = receipt;
            p.undoable = reversal.is_some();
            db.execute(
                "UPDATE chat_binding SET reversal=?1 WHERE page=?2",
                params![reversal, id.0.to_string()],
            )?;
            if let Some((next, mut card)) = replacement {
                if let (Authority::Approval(previous), Authority::Approval(reissued)) = (old, &next)
                    && previous.run == reissued.run
                {
                    // A reopened approval keeps its authored outcomes even on an
                    // offline host that cannot look up the mail research plan.
                    if card.yes_outcome.is_none() {
                        card.yes_outcome = p.card.yes_outcome.take();
                        card.yes_not_done = p.card.yes_not_done.take();
                    }
                    if card.no_outcome.is_none() {
                        card.no_outcome = p.card.no_outcome.take();
                        card.no_not_done = p.card.no_not_done.take();
                    }
                }
                if let Some(draft) = p.card.draft.take() {
                    p.previous_drafts.push(draft);
                }
                p.card = card;
                p.repeats = mail_decisions::metadata(db, &next)?;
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

fn delay_notice_text(message: &mut ChatMessage) -> Result<&mut String> {
    match &mut message.body {
        ChatBody::Service { text } => match text.as_mut_slice() {
            [TextPart::Text { text }] => Ok(text),
            _ => Err("expected delay notice lines".into()),
        },
        _ => Err("expected a delay notice".into()),
    }
}

fn render_missed(db: &Connection, notice: &str) -> Result<String> {
    let mut stmt = db.prepare(
        "SELECT detail FROM chat_missed_action_detail WHERE notice=?1 ORDER BY line_index",
    )?;
    let rows = stmt.query_map([notice], |row| row.get::<_, String>(0))?;
    let details = rows
        .map(|row| Ok(serde_json::from_str::<MissedNotice>(&row?)?))
        .collect::<Result<Vec<_>>>()?;
    Ok(missed_notice::render(&details.iter().collect::<Vec<_>>()))
}

fn collect_pending(
    db: &Connection,
    morning: &mut Vec<DecisionPage>,
) -> Result<Vec<(String, PageId)>> {
    let mut stmt =
        db.prepare("SELECT message FROM chat_current WHERE pending > 0 ORDER BY position")?;
    let mut moved = vec![];
    let mut carried = vec![];
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for json in rows {
        let mut old: ChatMessage = serde_json::from_str(&json)?;
        let (ChatBody::Decisions { pages } | ChatBody::Morning { pages, .. }) = &mut old.body
        else {
            return Err("pending count on a message without decisions".into());
        };
        let origin = old.id.0.to_string();
        let (pending, rest) = std::mem::take(pages)
            .into_iter()
            .partition::<Vec<_>, _>(|p| p.state == DecisionState::Pending);
        *pages = rest;
        for page in pending {
            moved.push((origin.clone(), page.id));
            carried.push(page);
        }
        append(db, &old, None)?;
    }
    carried.append(morning);
    *morning = carried;
    Ok(moved)
}

fn follow_page(db: &Connection, mut link: ChatLink, before: i64) -> Result<ChatLink> {
    let Some(page) = link.page else {
        return Ok(link);
    };
    let mut stmt = db.prepare(
        "SELECT destination FROM chat_page_move WHERE message=?1 AND page=?2 AND position<?3",
    )?;
    while let Some(next) = stmt
        .query_row(
            params![link.message.0.to_string(), page.0.to_string(), before],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        link.message = MessageId(Uuid::parse_str(&next)?);
    }
    Ok(link)
}

fn snapshot_at(db: &Connection, link: ChatLink, before: i64) -> Result<Option<ChatMessage>> {
    let link = follow_page(db, link, before)?;
    let json = db
        .query_row(
            "SELECT message FROM chat_event WHERE id=?1 AND seq<?2 ORDER BY seq DESC LIMIT 1",
            params![link.message.0.to_string(), before],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    decode_link(json, link)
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
    decode_link(data, link)
}

fn decode_link(data: Option<String>, link: ChatLink) -> Result<Option<ChatMessage>> {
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

fn next_position(db: &Connection) -> Result<i64> {
    Ok(
        db.query_row("SELECT COALESCE(MAX(seq),0)+1 FROM chat_event", [], |r| {
            r.get(0)
        })?,
    )
}

fn insert(
    db: &Connection,
    at: i64,
    body: ChatBody,
    reply_to: Option<ChatLink>,
    notification: Option<String>,
    stable: bool,
) -> Result<ChatMessage> {
    let position = next_position(db)?;
    let m = ChatMessage {
        id: MessageId(if stable {
            crate::demo_starters::stable_id("chat-message", &position.to_string())
        } else {
            Uuid::new_v4()
        }),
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

// Same transaction as the user message and any linked service reply.
fn sent(db: &Connection, key: Option<Uuid>) -> Result<Option<ChatMessage>> {
    let Some(key) = key else { return Ok(None) };
    let message: Option<String> = db
        .query_row(
            "SELECT message FROM chat_send_receipt WHERE key=?1",
            [key.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    match message {
        Some(id) => lookup(
            db,
            ChatLink {
                message: MessageId(Uuid::parse_str(&id)?),
                page: None,
            },
        ),
        None => Ok(None),
    }
}

fn remember_send(db: &Connection, key: Option<Uuid>, message: MessageId) -> Result<()> {
    if let Some(key) = key {
        db.execute(
            "INSERT INTO chat_send_receipt (key,message) VALUES (?1,?2)",
            params![key.to_string(), message.0.to_string()],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missed_actions_from_separate_polls_share_one_notice_per_minute() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("chat.sqlite");
        let target = || ChatPageRevision {
            message: MessageId(Uuid::new_v4()),
            page: PageId(Uuid::new_v4()),
            revision: 0,
        };
        let (first, second, third, later) = (target(), target(), target(), target());
        let notice = |action: &str, reason: &str| {
            MissedNotice::new(
                &DecisionCard {
                    question: plain("Опубликовать уведомление в чате?"),
                    draft: Some(ChatDraft {
                        caption: plain(""),
                        text: action.into(),
                        scenario: None,
                    }),
                    extra: None,
                    yes_label: "Да".into(),
                    no_label: "Нет".into(),
                    yes_outcome: None,
                    no_outcome: None,
                    yes_not_done: None,
                    no_not_done: None,
                },
                reason,
                super::super::SERVICE_RETRY,
            )
        };
        let waiting = super::super::SERVICE_WAIT;
        let store = ChatStore::open(&path)?;
        let one = store
            .publish_missed_actions(
                60_025,
                &[(first, notice("Обновить срок поручения", waiting))],
            )?
            .expect("first notice");
        assert_eq!(one.reply_to.unwrap().page, Some(first.page));
        store.read(one.id)?;
        drop(store);

        let store = ChatStore::open(&path)?;
        let grouped = store
            .publish_missed_actions(
                62_200,
                &[
                    (first, notice("Повторный отчёт", waiting)),
                    (second, notice("Опубликовать отчёт команды", waiting)),
                    (third, notice("Отправить протокол встречи", waiting)),
                ],
            )?
            .expect("grouped notice");
        assert_eq!(grouped.id, one.id);
        assert_eq!(grouped.position, one.position);
        assert!(grouped.reply_to.is_none());
        assert!(!grouped.read_by_user);
        assert_eq!(
            grouped.body,
            ChatBody::Service {
                text: plain(
                    "Ещё не выполнил три действия: обновить срок поручения, опубликовать отчёт команды, отправить протокол встречи — сервис пока не отвечает. Сделаю, как только он ответит."
                )
            }
        );
        assert!(store.update_missed_action(
            second,
            &notice("Опубликовать отчёт команды", "сервис отклонил запрос")
        )?);
        let next_notice = store
            .publish_missed_actions(120_000, &[(later, notice("Подготовить отчёт", waiting))])?
            .expect("separate notice for next minute");
        assert_ne!(next_notice.id, grouped.id);
        let history = store.history(None, 20)?.messages;
        assert_eq!(history.len(), 2);
        let updated = &history
            .iter()
            .find(|message| message.id == one.id)
            .unwrap()
            .body;
        assert_eq!(
            updated,
            &ChatBody::Service {
                text: plain(
                    "Ещё не выполнил три действия: обновить срок поручения, отправить протокол встречи — сервис пока не отвечает, а опубликовать отчёт команды — сервис отклонил запрос. Сделаю, как только он ответит."
                )
            }
        );
        Ok(())
    }

    #[test]
    fn reissued_approval_keeps_stored_outcomes_when_the_replacement_has_none() -> Result<()> {
        use cynosure_contract::channel::{InvocationId, InvocationRef, RunId};

        let chat = ChatStore::open(Path::new(":memory:"))?;
        let authority = |id: &str| {
            Authority::Approval(InvocationRef {
                run: RunId("fixture".into()),
                invocation: InvocationId(id.into()),
            })
        };
        let replacement = DecisionCard {
            question: plain("Дать Сергею доступ к CRM?"),
            extra: None,
            draft: None,
            yes_label: "Да".into(),
            no_label: "Нет".into(),
            yes_outcome: None,
            no_outcome: None,
            yes_not_done: None,
            no_not_done: None,
        };
        let page = DecisionPage {
            id: PageId(Uuid::new_v4()),
            revision: 1,
            kind: DecisionKind::ExactApproval,
            card: DecisionCard {
                yes_outcome: Some("Выдам доступ".into()),
                yes_not_done: Some("Ещё не выдал доступ".into()),
                no_outcome: Some("Отклонено".into()),
                ..replacement.clone()
            },
            previous_drafts: vec![],
            state: DecisionState::Approved,
            undoable: false,
            change_until: Some(20),
            respond_by: None,
            receipt: None,
            editable: None,
            repeats: None,
            requester_plural: None,
        };
        let old = authority("original");
        let message = chat.publish(
            "fixture/approval",
            10,
            ChatBody::Decisions {
                pages: vec![page.clone()],
            },
            None,
            &[(old.clone(), page.clone())],
        )?;
        chat.transition(
            ChatLink {
                message: message.id,
                page: Some(page.id),
            },
            &old,
            DecisionState::Pending,
            Some((authority("reopened"), replacement)),
            None,
        )?;
        let pending = chat.pending_pages()?;
        assert_eq!(pending[0].card, page.card);
        Ok(())
    }

    #[test]
    fn morning_moves_authored_approval_but_preserves_reply_snapshots() -> Result<()> {
        let chat = ChatStore::open(Path::new(":memory:"))?;
        let pending = DecisionPage {
            id: PageId(Uuid::new_v4()),
            revision: 1,
            kind: DecisionKind::ExactApproval,
            card: DecisionCard {
                question: plain("Enable fixture workflow?"),
                extra: None,
                draft: None,
                yes_label: "Enable".into(),
                no_label: "Reject".into(),
                yes_outcome: None,
                no_outcome: None,
                yes_not_done: None,
                no_not_done: None,
            },
            previous_drafts: vec![],
            state: DecisionState::Pending,
            undoable: false,
            change_until: None,
            respond_by: None,
            receipt: None,
            editable: None,
            repeats: None,
            requester_plural: None,
        };
        let decided = DecisionPage {
            id: PageId(Uuid::new_v4()),
            state: DecisionState::Rejected,
            ..pending.clone()
        };
        let origin = chat.write(|db| {
            let message = chat.insert(
                db,
                1,
                ChatBody::Decisions {
                    pages: vec![pending.clone(), decided.clone()],
                },
                None,
                None,
            )?;
            db.execute(
                "INSERT INTO authored_proposal VALUES (?1,?2,'actor','fixture','commit','{}',NULL)",
                params![pending.id.0.to_string(), message.id.0.to_string()],
            )?;
            Ok(message)
        })?;
        let old_link = ChatLink {
            message: origin.id,
            page: Some(pending.id),
        };
        let send_reply = || -> Result<ChatMessage> {
            Ok(chat
                .send(
                    2,
                    ChatSend {
                        scenario_revision: None,
                        text: "Fixture reply".into(),
                        reply_to: Some(old_link),
                    },
                )?
                .expect("reply target"))
        };
        let before = send_reply()?;
        let body = ChatBody::Morning {
            date: "2026-12-11".into(),
            time_zone: "Europe/Moscow".into(),
            pages: vec![],
            done: vec![],
            day: vec![],
            day_groups: vec![],
            summary: None,
        };
        let morning = chat.publish(
            "fixture/morning",
            3,
            body.clone(),
            Some("Digest".into()),
            &[],
        )?;
        let after = send_reply()?;
        assert_eq!(after.reply_to, Some(old_link));
        assert_eq!(morning.body.pages(), std::slice::from_ref(&pending));
        for (reply, expected) in [(&before, origin.id), (&after, morning.id)] {
            let snapshot = chat
                .reply_snapshot(old_link, reply.position.parse()?)?
                .unwrap();
            assert_eq!(snapshot.id, expected);
            assert_eq!(snapshot.body.pages()[0], pending);
        }
        let unchanged = chat
            .get(ChatLink {
                message: origin.id,
                page: Some(decided.id),
            })?
            .unwrap();
        assert_eq!(unchanged.body.pages(), &[decided]);
        chat.decide_workflow(
            "actor",
            4,
            ChatDecision {
                target: ChatPageRevision {
                    message: morning.id,
                    page: pending.id,
                    revision: pending.revision,
                },
                answer: ChatAnswer::No,
            },
            |_| panic!("rejecting must not check or enable the workflow"),
        )?;
        let replay = chat.publish("fixture/morning", 5, body, Some("Digest".into()), &[])?;
        assert_eq!(replay.id, morning.id);
        assert_eq!(replay.body.pages()[0].state, DecisionState::Rejected);
        assert_eq!(chat.history(None, 10)?.pending_count, 0);
        assert_eq!(
            chat.changes(0, 20)?
                .iter()
                .filter(|event| event.notification.is_some())
                .count(),
            1
        );
        Ok(())
    }
}
