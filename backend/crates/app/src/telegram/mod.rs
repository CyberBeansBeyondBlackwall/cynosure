//! Standalone consumer of opted-in chat creations. Not installed by the web host.
mod bot;
#[cfg(test)]
mod tests;

use std::{
    env,
    path::{Path, PathBuf},
    time::Duration,
};

use cynosure_contract::chat::{ChatBody, ChatChange};
use reqwest::Url;
use rusqlite::{Connection, OpenFlags, params};

use crate::chat::ChatStore;
use bot::Bot;

type Outcome<T> = Result<T, &'static str>;
const BATCH: u32 = 64;

struct Config {
    database: PathBuf,
    origin: String,
    recipient: i64,
    token: String,
}

impl Config {
    fn from_env() -> Outcome<Self> {
        if env::var("CYNOSURE_TELEGRAM_ENABLED").as_deref() != Ok("1") {
            return Err("Telegram worker requires CYNOSURE_TELEGRAM_ENABLED=1");
        }
        let database = env::var_os("CYNOSURE_TELEGRAM_DB")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or("CYNOSURE_TELEGRAM_DB must be an absolute user database path")?;
        let origin = env::var("CYNOSURE_TELEGRAM_WEB_ORIGIN")
            .map_err(|_| "CYNOSURE_TELEGRAM_WEB_ORIGIN is required")?;
        let recipient = env::var("CYNOSURE_TELEGRAM_CHAT_ID")
            .ok()
            .and_then(|id| id.parse::<i64>().ok())
            .filter(|id| *id != 0)
            .ok_or("CYNOSURE_TELEGRAM_CHAT_ID must be a nonzero numeric chat ID")?;
        let token = env::var("CYNOSURE_TELEGRAM_BOT_TOKEN")
            .map_err(|_| "CYNOSURE_TELEGRAM_BOT_TOKEN is required")?;
        if !valid_token(&token) {
            return Err("CYNOSURE_TELEGRAM_BOT_TOKEN has invalid format");
        }
        Ok(Self {
            database,
            origin: web_origin(&origin)?,
            recipient,
            token,
        })
    }
}

fn valid_token(token: &str) -> bool {
    token.split_once(':').is_some_and(|(id, secret)| {
        !id.is_empty()
            && id.bytes().all(|c| c.is_ascii_digit())
            && !secret.is_empty()
            && secret
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
    })
}

fn web_origin(raw: &str) -> Outcome<String> {
    let invalid = "CYNOSURE_TELEGRAM_WEB_ORIGIN must be a bare HTTPS origin";
    let authority = raw.strip_prefix("https://").ok_or(invalid)?;
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    if authority.is_empty()
        || authority.contains(['/', '\\', '@', '?', '#'])
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(invalid);
    }
    let url = Url::parse(raw).map_err(|_| invalid)?;
    if url.host().is_none() || url.origin().ascii_serialization().len() > 512 {
        return Err(invalid);
    }
    Ok(url.origin().ascii_serialization())
}

struct Worker {
    chat: ChatStore,
    position: Connection,
    origin: String,
}

impl Worker {
    fn open(database: &Path, origin: String) -> Outcome<Self> {
        let init_error =
            "could not initialize Telegram delivery position in the user chat database";
        let position = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(|_| init_error)?;
        position
            .busy_timeout(Duration::from_secs(5))
            .map_err(|_| init_error)?;
        let has_chat: bool = position.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='chat_event')",
            [], |row| row.get(0)
        ).map_err(|_| init_error)?;
        if !has_chat {
            return Err(init_error);
        }
        let chat = ChatStore::open(database).map_err(|_| init_error)?;
        let tail = chat
            .history(None, 0)
            .map_err(|_| init_error)?
            .cursor
            .parse::<i64>()
            .map_err(|_| init_error)?;
        position
            .execute_batch(
                "PRAGMA synchronous=FULL;
             CREATE TABLE IF NOT EXISTS telegram_delivery (
                 singleton INTEGER PRIMARY KEY CHECK (singleton=1),
                 seq INTEGER NOT NULL CHECK (seq>=0)
             ) STRICT;",
            )
            .map_err(|_| init_error)?;
        // First enable starts at the current tail, never historical notifications.
        position
            .execute(
                "INSERT OR IGNORE INTO telegram_delivery VALUES (1,?1)",
                [tail],
            )
            .map_err(|_| init_error)?;
        Ok(Self {
            chat,
            position,
            origin,
        })
    }

    async fn poll(&self, bot: &Bot) -> Outcome<bool> {
        let mut after: i64 = self
            .position
            .query_row(
                "SELECT seq FROM telegram_delivery WHERE singleton=1",
                [],
                |row| row.get(0),
            )
            .map_err(|_| "could not read Telegram delivery position")?;
        let changes = self
            .chat
            .changes(after, BATCH)
            .map_err(|_| "could not read chat changes for Telegram")?;
        let has_changes = !changes.is_empty();
        for change in changes {
            let sequence = change
                .sequence
                .parse::<i64>()
                .map_err(|_| "invalid chat journal position")?;
            let notice = outbound(change, &self.origin);
            // Telegram has no sendMessage idempotency key. Claim durably before
            // I/O so a crash or lost response cannot turn into a second attempt.
            let claimed = self
                .position
                .execute(
                    "UPDATE telegram_delivery SET seq=?1 WHERE singleton=1 AND seq=?2 AND seq<?1",
                    params![sequence, after],
                )
                .map_err(|_| "could not commit Telegram delivery position")?;
            if claimed != 1 {
                return Err(
                    "Telegram delivery position changed; run only one worker per user database",
                );
            }
            after = sequence;
            if let Some(text) = notice {
                bot.send(&text).await?;
            }
        }
        Ok(has_changes)
    }
}

fn outbound(change: ChatChange, origin: &str) -> Option<String> {
    if !change.created || matches!(change.message.body, ChatBody::User { .. }) {
        return None;
    }
    let notice = change.notification?;
    // Bound the flow-provided summary, not the link. Do not derive text from
    // the card or chat message, and do not apply Telegram markup.
    let mut chars = notice.text.trim().chars();
    let mut summary: String = chars.by_ref().take(512).collect();
    if chars.next().is_some() {
        summary.push('…');
    }
    let href = notice.target.href();
    Some(format!("{summary}\n\n{origin}{href}"))
}

/// Exit diagnostics deliberately contain only fixed strings, not provider errors.
pub async fn run_from_env() -> Outcome<()> {
    let config = Config::from_env()?;
    let bot = Bot::production(&config.token, config.recipient)?;
    let worker = Worker::open(&config.database, config.origin)?;
    eprintln!("Telegram worker ready");
    loop {
        if !worker.poll(&bot).await? {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}
