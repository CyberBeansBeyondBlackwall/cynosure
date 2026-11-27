use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct EntityLink {
    pub entity: String,
    pub text: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProfileLine {
    pub text: String,
    pub source: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ProfileRelatedKind {
    Task,
    Mail,
    Request,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProfileRelated {
    pub id: String,
    pub kind: ProfileRelatedKind,
    pub title: ProfileLine,
    pub due: Option<ProfileLine>,
    pub status: Option<ProfileLine>,
    pub waiting: Option<ProfileLine>,
    pub relation_sources: Vec<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct EntityProfile {
    pub id: String,
    pub name: ProfileLine,
    pub role: Option<ProfileLine>,
    pub facts: Vec<ProfileLine>,
    pub related: Vec<ProfileRelated>,
    pub related_truncated: bool,
}
