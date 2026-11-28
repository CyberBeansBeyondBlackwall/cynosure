//! User-local, source-backed tasks. Selection is explicit: an inbound email,
//! meeting or assignment by itself does not imply a hands-only action.
mod scenarios;
mod store;
pub use scenarios::{Candidate, MONDAY, Selection, create_monday_schedule};
pub(crate) use store::Store;
pub(crate) const DEFAULT_CAP: u32 = 5;

use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Open,
    Done,
    Dropped,
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TodoContent {
    Mail {
        sender: String,
        email: String,
        subject: String,
        reply_url: Option<String>,
        person: Option<String>,
    },
    Action {
        title: String,
        entity: Option<String>,
    },
}

#[derive(Clone, Debug, Serialize, TS)]
pub struct TodoRow {
    pub id: String,
    pub source: String,
    pub why: String,
    pub content: TodoContent,
    pub status: TodoStatus,
    pub carried: Option<String>,
}

#[derive(Debug, Serialize, TS)]
pub struct TodoView {
    pub active: u32,
    pub mail: Vec<TodoRow>,
    pub actions: Vec<TodoRow>,
    pub monday: Vec<TodoRow>,
    pub waiting: Vec<TodoRow>,
    pub overflow: u32,
}

#[derive(Deserialize, TS)]
pub struct TodoUpdate {
    pub id: String,
    pub from: TodoStatus,
    pub to: TodoStatus,
}

#[derive(Serialize, TS)]
pub struct TodoLetter {
    pub body: String,
}

fn carry(date: NaiveDate, today: NaiveDate) -> Option<String> {
    let age = (today - date).num_days();
    if age <= 0 {
        return None;
    }
    if age == 1 {
        return Some("со вчера".into());
    }
    if age < 7 {
        return Some(
            [
                "с понедельника",
                "со вторника",
                "со среды",
                "с четверга",
                "с пятницы",
                "с субботы",
                "с воскресенья",
            ][date.weekday().num_days_from_monday() as usize]
                .into(),
        );
    }
    Some(date.format("с %d.%m.%Y").to_string())
}
pub(crate) use scenarios::{action_item_id, letter, mail_item_id};

impl Store {
    pub(crate) async fn tick(
        &self,
        journal: &dyn cynosure_contract::journal::Journal,
        zone: chrono_tz::Tz,
    ) -> crate::Result<()> {
        scenarios::tick(self, journal, zone).await
    }
}

pub(crate) fn command(text: &str) -> Option<&'static str> {
    match text.trim() {
        "/задачи" => Some("Задачи"),
        "/списки" => Some("Списки"),
        "/день" => Some("День"),
        _ => None,
    }
}
