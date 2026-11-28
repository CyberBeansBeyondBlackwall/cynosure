use std::{path::Path, sync::Mutex, time::Duration};

use chrono::NaiveDate;
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior::Immediate, params,
};

use super::{TodoContent, TodoRow, TodoStatus, TodoUpdate, TodoView, carry};
use crate::Result;

pub(crate) struct Store {
    db: Mutex<Connection>,
    cap: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Destination {
    Today,
    Monday,
}
impl Destination {
    fn name(self) -> &'static str {
        match self {
            Self::Today => "today",
            Self::Monday => "monday",
        }
    }
}

pub(super) struct Item {
    pub id: String,
    pub source: String,
    pub why: String,
    pub content: TodoContent,
    pub date: NaiveDate,
    pub destination: Destination,
}

impl Store {
    pub(crate) fn open(path: &Path, cap: u32) -> Result<Self> {
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS todo_item (
            id TEXT PRIMARY KEY, source TEXT NOT NULL, why TEXT NOT NULL, content TEXT NOT NULL,
            destination TEXT NOT NULL, eligible TEXT NOT NULL, admitted TEXT, state TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS todo_mail_repeat (
            letter_source TEXT PRIMARY KEY, todo_id TEXT NOT NULL REFERENCES todo_item(id),
            received_at INTEGER NOT NULL) STRICT, WITHOUT ROWID;
            CREATE INDEX IF NOT EXISTS todo_mail_repeat_history ON todo_mail_repeat(todo_id, received_at);
            CREATE TABLE IF NOT EXISTS todo_overflow (
            id TEXT NOT NULL, day TEXT NOT NULL, PRIMARY KEY(id,day));
            CREATE TABLE IF NOT EXISTS todo_scheduler (singleton INTEGER PRIMARY KEY CHECK(singleton=1), cursor INTEGER NOT NULL);")?;
        Ok(Self {
            db: Mutex::new(db),
            cap,
        })
    }
    /// N: action tasks a day may hold; mail tasks do not count.
    pub(crate) fn cap(&self) -> u32 {
        self.cap
    }
    fn write<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let mut db = self.db.lock().expect("todo database lock");
        let tx = db.transaction_with_behavior(Immediate)?;
        let value = f(&tx)?;
        tx.commit()?;
        Ok(value)
    }
    fn space(&self, db: &Connection, day: &str) -> Result<bool> {
        // Closed rows reserve their place for the day they were admitted;
        // older closed rows remain reversible without blocking new work.
        let count: u32 = db.query_row(
            "SELECT count(*) FROM todo_item WHERE admitted <= ?1
            AND json_extract(content,'$.kind')='action' AND (state='open' OR admitted >= ?1)",
            [day],
            |r| r.get(0),
        )?;
        Ok(count < self.cap)
    }
    pub(super) fn admit(&self, mut items: Vec<Item>) -> Result<()> {
        items.sort_by(|a, b| (a.date, &a.id).cmp(&(b.date, &b.id)));
        self.write(|db| {
            for item in items {
                if db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM todo_item WHERE id=?1)",
                    [&item.id],
                    |r| r.get::<_, bool>(0),
                )? {
                    continue;
                }
                let day = item.date.to_string();
                let today = item.destination == Destination::Today;
                if today
                    && matches!(item.content, TodoContent::Action { .. })
                    && !self.space(db, &day)?
                {
                    db.execute(
                        "INSERT OR IGNORE INTO todo_overflow VALUES (?1,?2)",
                        params![item.id, day],
                    )?;
                    continue;
                }
                db.execute(
                    "INSERT INTO todo_item VALUES (?1,?2,?3,?4,?5,?6,?7,'open')",
                    params![
                        item.id,
                        item.source,
                        item.why,
                        serde_json::to_string(&item.content)?,
                        item.destination.name(),
                        day,
                        today.then_some(&day)
                    ],
                )?;
            }
            Ok(())
        })
    }
    /// Attach a source to a still-open task. A committed attachment can be
    /// replayed even if the user has subsequently closed the task.
    pub(crate) fn attach_mail_repeat(
        &self,
        id: &str,
        source: &str,
        received_at: i64,
    ) -> Result<bool> {
        self.write(|db| {
            let existing: Option<(String, i64)> = db
                .query_row(
                    "SELECT todo_id,received_at FROM todo_mail_repeat WHERE letter_source=?1",
                    [source],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((prior, at)) = existing {
                return Ok(prior == id && at == received_at);
            }
            Ok(db.execute(
                "INSERT INTO todo_mail_repeat (letter_source,todo_id,received_at)
                 SELECT ?2,id,?3 FROM todo_item WHERE id=?1 AND state='open' AND admitted IS NOT NULL
                   AND source<>?2",
                params![id, source, received_at],
            )? == 1)
        })
    }

    pub(super) fn cursor(&self) -> Result<u64> {
        let db = self.db.lock().expect("todo database lock");
        Ok(db
            .query_row(
                "SELECT cursor FROM todo_scheduler WHERE singleton=1",
                [],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .unwrap_or(0)
            .try_into()?)
    }
    pub(super) fn scheduled(&self, sequence: u64, date: Option<NaiveDate>) -> Result<()> {
        let sequence = i64::try_from(sequence)?;
        self.write(|db| {
            if db.query_row("SELECT EXISTS(SELECT 1 FROM todo_scheduler WHERE cursor >= ?1)", [sequence], |r| r.get::<_,bool>(0))? { return Ok(()); }
            if let Some(date) = date {
                let day = date.to_string();
                let mut query = db.prepare("SELECT id FROM todo_item WHERE destination='monday' AND admitted IS NULL AND eligible <= ?1 ORDER BY eligible,id")?;
                for id in query.query_map([&day], |r| r.get::<_,String>(0))? {
                    let id = id?;
                    if self.space(db, &day)? {
                        db.execute("UPDATE todo_item SET admitted=?1 WHERE id=?2", params![day,id])?;
                    } else {
                        db.execute("INSERT OR IGNORE INTO todo_overflow VALUES (?1,?2)", params![id,day])?;
                    }
                }
            }
            db.execute("INSERT INTO todo_scheduler VALUES (1,?1) ON CONFLICT(singleton) DO UPDATE SET cursor=max(cursor,excluded.cursor)", [sequence])?;
            Ok(())
        })
    }
    pub(crate) fn view(&self, today: NaiveDate) -> Result<TodoView> {
        let db = self.db.lock().expect("todo database lock");
        let mut view = TodoView {
            active: 0,
            mail: vec![],
            actions: vec![],
            monday: vec![],
            waiting: vec![],
            overflow: db.query_row(
                "SELECT count(*) FROM todo_overflow WHERE day=?1",
                [today.to_string()],
                |r| r.get(0),
            )?,
        };
        let mut query = db.prepare(
            "SELECT id,source,why,content,state,destination,admitted FROM todo_item
            ORDER BY admitted, id",
        )?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let date: Option<String> = row.get(6)?;
            let date = date.map(|d| d.parse::<NaiveDate>()).transpose()?;
            let status = match row.get::<_, String>(4)?.as_str() {
                "open" => TodoStatus::Open,
                "done" => TodoStatus::Done,
                "dropped" => TodoStatus::Dropped,
                _ => return Err("invalid persisted todo status".into()),
            };
            let item = TodoRow {
                id: row.get(0)?,
                source: row.get(1)?,
                why: row.get(2)?,
                content: serde_json::from_str(&row.get::<_, String>(3)?)?,
                status,
                carried: date.and_then(|d| carry(d, today)),
            };
            if row.get::<_, String>(5)? == "monday" {
                view.monday.push(item.clone());
            }
            if date.is_some_and(|d| d <= today) {
                if status == TodoStatus::Open {
                    view.active += 1;
                }
                match item.content {
                    TodoContent::Mail { .. } => view.mail.push(item),
                    TodoContent::Action { .. } => view.actions.push(item),
                }
            }
        }
        Ok(view)
    }
    pub(crate) fn update(&self, input: TodoUpdate) -> Result<bool> {
        let state = |s| match s {
            TodoStatus::Open => "open",
            TodoStatus::Done => "done",
            TodoStatus::Dropped => "dropped",
        };
        if (input.from == TodoStatus::Open) == (input.to == TodoStatus::Open) {
            return Ok(false);
        }
        self.write(|db| {
            Ok(db.execute(
                "UPDATE todo_item SET state=?1 WHERE id=?2 AND state=?3 AND admitted IS NOT NULL",
                params![state(input.to), input.id, state(input.from)],
            )? == 1)
        })
    }
    pub(crate) fn letter_source(&self, id: &str) -> Result<Option<String>> {
        let db = self.db.lock().expect("todo database lock");
        Ok(db.query_row("SELECT source FROM todo_item WHERE id=?1 AND json_extract(content,'$.kind')='mail'", [id], |r| r.get(0)).optional()?)
    }

    pub(super) fn open_reply_sources(&self) -> Result<Vec<String>> {
        let db = self.db.lock().expect("todo database lock");
        let mut query = db.prepare(
            "SELECT DISTINCT source FROM todo_item WHERE admitted IS NOT NULL
             AND state='open' AND json_extract(content,'$.kind')='mail'",
        )?;
        Ok(query
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn day(n: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, n).unwrap()
    }
    fn action(id: &str, date: u32, destination: Destination) -> Item {
        Item {
            id: id.into(),
            source: "synthetic:meeting".into(),
            why: "Prepare for review".into(),
            content: TodoContent::Action {
                title: id.into(),
                entity: None,
            },
            date: day(date),
            destination,
        }
    }
    fn reply(id: &str, date: u32) -> Item {
        Item {
            content: TodoContent::Mail {
                sender: "Synthetic person".into(),
                email: "person@example.test".into(),
                subject: id.into(),
                reply_url: None,
                person: None,
            },
            ..action(id, date, Destination::Today)
        }
    }
    #[test]
    fn limits_admission_not_mail_and_keeps_dropped_row_through_reopen() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("todo.sqlite");
        let store = Store::open(&path, 1)?;
        store.admit(vec![
            action("older", 7, Destination::Today),
            reply("new", 10),
            reply("recent", 9),
            action("extra", 10, Destination::Today),
        ])?;
        let v = store.view(day(10))?;
        assert_eq!((v.active, v.actions.len(), v.overflow), (3, 1, 1));
        assert_eq!(v.actions[0].carried.as_deref(), Some("с понедельника"));
        assert_eq!(v.mail[0].id, "recent");
        assert_eq!(v.mail[0].carried.as_deref(), Some("со вчера"));
        assert_eq!(v.mail[1].carried, None);
        let update = |from, to| TodoUpdate {
            id: "older".into(),
            from,
            to,
        };
        assert!(store.update(update(TodoStatus::Open, TodoStatus::Dropped))?);
        assert!(!store.update(update(TodoStatus::Open, TodoStatus::Done))?);
        drop(store);
        let store = Store::open(&path, 1)?;
        let v = store.view(day(10))?;
        assert_eq!(v.active, 2);
        assert_eq!(v.actions[0].id, "older");
        assert_eq!(v.actions[0].status, TodoStatus::Dropped);
        assert!(store.update(update(TodoStatus::Dropped, TodoStatus::Open))?);
        assert_eq!(store.view(day(10))?.active, 3);
        Ok(())
    }
    #[test]
    fn sunday_and_duplicate_occurrences_do_not_admit_monday_rows() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(&dir.path().join("todo.sqlite"), 1)?;
        store.admit(vec![
            action("week", 6, Destination::Monday),
            action("future", 8, Destination::Monday),
        ])?;
        store.scheduled(1, None)?;
        assert_eq!(store.view(day(6))?.active, 0);
        store.scheduled(2, Some(day(7)))?;
        store.scheduled(2, Some(day(14)))?;
        let v = store.view(day(14))?;
        assert_eq!(v.active, 1);
        assert_eq!(v.actions[0].id, "week");
        assert_eq!(v.monday.len(), 2);
        assert_eq!(v.overflow, 0);
        Ok(())
    }
}
