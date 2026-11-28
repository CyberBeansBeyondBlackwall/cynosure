use std::{fmt::Write, path::PathBuf, sync::Arc, time::Duration};

use chrono::{DateTime, Days, NaiveDate, Timelike, Utc};
use chrono_tz::Europe::Moscow;
use cynosure_contract::channel::InvocationRef;
use cynosure_llm_client::{
    CallObserver, OpenAiThink, OpenRouterKeyUsage, ProviderUsage, ThinkError,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::{connect, now};
use crate::Result;

pub(super) const ADMIN: i64 = 462192004;

pub(super) struct Usage {
    database: PathBuf,
    key_id: String,
    thresholds: Vec<f64>,
}

#[derive(Default)]
struct Totals {
    calls: i64,
    input: i64,
    output: i64,
    missing_cost: i64,
    cost: f64,
}

impl Totals {
    fn read(row: &rusqlite::Row<'_>, offset: usize) -> rusqlite::Result<Self> {
        Ok(Self {
            calls: row.get(offset)?,
            input: row.get(offset + 1)?,
            output: row.get(offset + 2)?,
            missing_cost: row.get(offset + 3)?,
            cost: row.get(offset + 4)?,
        })
    }

    fn line(&self) -> String {
        let mut line = format!(
            "${:.6} · {} выз. · {} вх. / {} вых. ток.",
            self.cost, self.calls, self.input, self.output
        );
        if self.missing_cost != 0 {
            write!(line, " · без цены: {}", self.missing_cost).expect("write to string");
        }
        line
    }
}

pub(super) fn initialize(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS model_call (
            id INTEGER PRIMARY KEY,
            actor TEXT NOT NULL,
            step TEXT NOT NULL,
            model TEXT NOT NULL,
            at INTEGER NOT NULL,
            input_tokens INTEGER,
            output_tokens INTEGER,
            reasoning_tokens INTEGER,
            cost REAL
        ) STRICT;
        CREATE INDEX IF NOT EXISTS model_call_actor_at ON model_call(actor, at);
        CREATE INDEX IF NOT EXISTS model_call_at ON model_call(at);
        CREATE TABLE IF NOT EXISTS key_usage (
            key_id TEXT PRIMARY KEY,
            observed INTEGER NOT NULL,
            remaining REAL,
            spent REAL NOT NULL,
            daily REAL NOT NULL
        ) STRICT;
        CREATE TABLE IF NOT EXISTS key_alert (
            key_id TEXT NOT NULL,
            threshold REAL NOT NULL,
            PRIMARY KEY(key_id, threshold)
        ) STRICT;
        CREATE TABLE IF NOT EXISTS daily_usage_alert (
            day TEXT PRIMARY KEY
        ) STRICT;
    ",
    )?;
    Ok(())
}

impl Usage {
    pub(super) fn new(database: PathBuf, key: &str, thresholds: &str) -> Result<Self> {
        use sha2::{Digest, Sha256};
        let mut thresholds: Vec<f64> = thresholds
            .split(',')
            .map(|value| value.trim().parse())
            .collect::<std::result::Result<_, _>>()
            .map_err(|_| "invalid CYNOSURE_USAGE_THRESHOLDS")?;
        if thresholds.len() > 16
            || thresholds
                .iter()
                .any(|value| !value.is_finite() || *value <= 0.0)
        {
            return Err("CYNOSURE_USAGE_THRESHOLDS requires 1–16 positive USD amounts".into());
        }
        thresholds.sort_by(|a, b| b.total_cmp(a));
        thresholds.dedup();
        Ok(Self {
            database,
            key_id: format!("{:x}", Sha256::digest(key.as_bytes())),
            thresholds,
        })
    }

    pub(super) async fn run(&self, provider: &OpenAiThink, bot: &super::bot::Bot) {
        let mut tick = tokio::time::interval(Duration::from_secs(300));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            if self.poll(provider, bot, wall_time()).await.is_err() {
                eprintln!("OpenRouter key usage could not be refreshed");
            }
        }
    }

    pub(super) async fn poll(
        &self,
        provider: &OpenAiThink,
        bot: &super::bot::Bot,
        at: DateTime<Utc>,
    ) -> Result<()> {
        let key = provider.openrouter_key_usage().await?;
        for notice in self.record_key(key, at)? {
            if bot.send(ADMIN, &notice, false).await.is_err() {
                eprintln!("usage Telegram notification could not be delivered");
            }
        }
        Ok(())
    }

    fn record_key(&self, key: OpenRouterKeyUsage, at: DateTime<Utc>) -> Result<Vec<String>> {
        let local = at.with_timezone(&Moscow);
        let mut conn = connect(&self.database)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR REPLACE INTO key_usage VALUES (?1,?2,?3,?4,?5)",
            params![
                self.key_id,
                at.timestamp(),
                key.remaining,
                key.spent,
                key.daily
            ],
        )?;
        let mut notices = Vec::new();
        if let Some(remaining) = key.remaining {
            for threshold in self.thresholds.iter().filter(|&&value| remaining < value) {
                let new = tx.execute(
                    "INSERT OR IGNORE INTO key_alert VALUES (?1,?2)",
                    params![self.key_id, threshold],
                )?;
                if new != 0 {
                    notices.push(format!(
                        "Ключ OpenRouter пересёк порог ${threshold}. Остаток ${remaining:.4}."
                    ));
                }
            }
        }
        if local.hour() >= 9 {
            let yesterday = local.date_naive() - Days::new(1);
            let new = tx.execute(
                "INSERT OR IGNORE INTO daily_usage_alert VALUES (?1)",
                [yesterday.to_string()],
            )?;
            if new != 0 {
                notices.push(summary(&tx, yesterday)?);
            }
        }
        // Telegram has no idempotency key. Commit each claim before delivery.
        tx.commit()?;
        Ok(notices)
    }

    pub(super) fn report(&self, at: DateTime<Utc>) -> Result<Vec<String>> {
        let today = at.with_timezone(&Moscow).date_naive();
        let mut conn = connect(&self.database)?;
        let tx = conn.transaction()?;
        let key = tx
            .query_row(
                "SELECT observed, remaining, spent, daily FROM key_usage WHERE key_id=?1",
                [&self.key_id],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Option<f64>>(1)?,
                        row.get::<_, f64>(2)?,
                        row.get::<_, f64>(3)?,
                    ))
                },
            )
            .optional()?;
        let mut lines = vec!["OpenRouter · расход стенда".into()];
        if let Some((observed, remaining, spent, daily)) = key {
            let remaining =
                remaining.map_or_else(|| "лимит не задан".into(), |value| format!("${value:.4}"));
            let checked = DateTime::from_timestamp(observed, 0)
                .ok_or("invalid key poll time")?
                .with_timezone(&Moscow);
            lines.push(format!(
                "Ключ · остаток {remaining} · сегодня ${daily:.6} · всего ${spent:.6}"
            ));
            lines.push(format!("Проверено {} МСК", checked.format("%d.%m %H:%M")));
        } else {
            lines.push("Остаток ключа пока недоступен.".into());
        }
        let (start, end) = bounds(today)?;
        lines.push(format!(
            "Сегодня (МСК) · {}",
            totals(&tx, start, end)?.line()
        ));
        lines.push(format!(
            "Всего по журналу · {}",
            totals(&tx, i64::MIN, i64::MAX)?.line()
        ));
        // The admission label is immutable, so old and new calls can use the same lookup.
        let invitation =
            "(SELECT label FROM reviewer_invitation WHERE telegram=CAST(actor AS INTEGER))";
        for (field, label) in [
            ("actor", "пользователям"),
            (invitation, "кодам приглашения"),
            ("step", "шагам"),
        ] {
            lines.push(format!("\nСегодня по {label}"));
            lines.extend(groups(&tx, field, start, end, i64::MAX)?);
            lines.push(format!("\nВсего по {label}"));
            lines.extend(groups(&tx, field, i64::MIN, i64::MAX, i64::MAX)?);
        }
        lines.push("\nСамые дорогие вызовы сегодня".into());
        let mut sql = tx.prepare(
            "SELECT actor, step, model, cost FROM model_call WHERE at>=?1 AND at<?2 AND cost IS NOT NULL
             ORDER BY cost DESC, id DESC LIMIT 5"
        )?;
        for row in sql.query_map(params![start, end], |row| {
            Ok(format!(
                "{} · {} · {} · ${:.6}",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, f64>(3)?
            ))
        })? {
            lines.push(row?);
        }
        Ok(telegram_messages(lines))
    }
}

pub(super) fn wall_time() -> DateTime<Utc> {
    DateTime::from_timestamp(now(), 0).expect("current timestamp is representable")
}

const AGGREGATES: &str = "count(*), coalesce(sum(input_tokens),0), coalesce(sum(output_tokens),0),
    count(*) - count(cost), coalesce(sum(cost),0)";

fn totals(conn: &Connection, start: i64, end: i64) -> Result<Totals> {
    Ok(conn.query_row(
        &format!("SELECT {AGGREGATES} FROM model_call WHERE at>=?1 AND at<?2"),
        params![start, end],
        |row| Totals::read(row, 0),
    )?)
}

fn groups(conn: &Connection, field: &str, start: i64, end: i64, limit: i64) -> Result<Vec<String>> {
    let mut statement = conn.prepare(&format!(
        "SELECT {field}, {AGGREGATES} FROM model_call WHERE at>=?1 AND at<?2
         GROUP BY {field} ORDER BY coalesce(sum(cost),0) DESC, {field} LIMIT ?3"
    ))?;
    let rows = statement.query_map(params![start, end, limit], |row| {
        Ok(format!(
            "{} · {}",
            row.get::<_, Option<String>>(0)?
                .unwrap_or_else(|| "Без кода".into()),
            Totals::read(row, 1)?.line()
        ))
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

fn bounds(day: NaiveDate) -> Result<(i64, i64)> {
    let midnight = |date: NaiveDate| -> Result<i64> {
        Ok(date
            .and_hms_opt(0, 0, 0)
            .ok_or("invalid usage date")?
            .and_local_timezone(Moscow)
            .single()
            .ok_or("invalid Moscow midnight")?
            .timestamp())
    };
    Ok((midnight(day)?, midnight(day + Days::new(1))?))
}

fn summary(conn: &Connection, day: NaiveDate) -> Result<String> {
    let (start, end) = bounds(day)?;
    let mut lines = vec![
        format!("Cynosure · сводка OpenRouter за {day} (МСК)"),
        totals(conn, start, end)?.line(),
    ];
    lines.push("\nПользователи · первые 3".into());
    lines.extend(groups(conn, "actor", start, end, 3)?);
    lines.push("\nШаги · первые 3".into());
    lines.extend(groups(conn, "step", start, end, 3)?);
    Ok(lines.join("\n"))
}

fn telegram_messages(lines: Vec<String>) -> Vec<String> {
    let mut messages = Vec::new();
    let mut message = String::new();
    for line in lines {
        // All lines are bounded by the metadata limit and contain no prompts.
        if message.len() + line.len() + 1 > 3500 {
            messages.push(std::mem::take(&mut message));
        }
        if !message.is_empty() {
            message.push('\n');
        }
        message.push_str(&line);
    }
    if !message.is_empty() {
        messages.push(message);
    }
    messages
}

struct Recorder {
    database: PathBuf,
    actor: String,
    hourly: u32,
}

pub(super) fn observer(database: PathBuf, actor: String, hourly: u32) -> Arc<dyn CallObserver> {
    Arc::new(Recorder {
        database,
        actor,
        hourly,
    })
}

impl CallObserver for Recorder {
    fn start(
        &self,
        invocation: &InvocationRef,
        model: &str,
    ) -> std::result::Result<i64, ThinkError> {
        self.reserve(invocation, model, now())
            .map_err(|_| ThinkError::Audit)?
            .ok_or(ThinkError::HourlyLimit)
    }

    fn finish(&self, id: i64, usage: ProviderUsage) -> std::result::Result<(), ThinkError> {
        connect(&self.database).and_then(|conn| {
            let token = |value: Option<u64>| value.and_then(|value| i64::try_from(value).ok());
            conn.execute(
                "UPDATE model_call SET model=coalesce(?2,model),input_tokens=?3,output_tokens=?4,reasoning_tokens=?5,cost=?6 WHERE id=?1",
                params![id, usage.model.as_deref().and_then(metadata), token(usage.input_tokens), token(usage.output_tokens),
                    token(usage.reasoning_tokens), usage.cost],
            )
        }).map_err(|_| ThinkError::Audit)?;
        Ok(())
    }
}

impl Recorder {
    fn reserve(
        &self,
        invocation: &InvocationRef,
        model: &str,
        at: i64,
    ) -> rusqlite::Result<Option<i64>> {
        let mut conn = connect(&self.database)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let oldest = at - 3600;
        let used: u32 = tx.query_row(
            "SELECT count(*) FROM model_call WHERE actor=?1 AND at>?2",
            params![self.actor, oldest],
            |row| row.get(0),
        )?;
        if used >= self.hourly {
            return Ok(None);
        }
        tx.execute(
            "INSERT INTO model_call(actor,step,model,at) VALUES (?1,?2,?3,?4)",
            params![
                self.actor,
                step(invocation),
                metadata(model).unwrap_or("unknown"),
                at
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(Some(id))
    }
}

fn metadata(value: &str) -> Option<&str> {
    (!value.is_empty()
        && value.len() <= 160
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_/.:@".contains(&b)))
    .then_some(value)
}

fn step(invocation: &InvocationRef) -> String {
    let run = &invocation.run.0;
    let scope = if run.starts_with("authored/") {
        "authored"
    } else {
        run.rsplit_once(['/', ':'])
            .map_or(run.as_str(), |(scope, _)| scope)
    };
    let scope = metadata(scope).unwrap_or("scenario");
    let step = metadata(&invocation.invocation.0).unwrap_or("step");
    format!("{scope} · {step}")
}
