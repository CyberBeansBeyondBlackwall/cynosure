use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct EntityLink {
    pub entity: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProfileLine {
    pub text: String,
    pub source: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProfileTranscriptSegment {
    pub offset: String,
    pub text: String,
    pub source: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ProfileRelatedKind {
    Task,
    Person,
    Meeting,
    Mail,
    Request,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProfileRelated {
    pub id: String,
    pub kind: ProfileRelatedKind,
    pub title: ProfileLine,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub start: Option<ProfileLine>,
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
    pub relationship: Option<ProfileLine>,
    pub email: Option<ProfileLine>,
    pub kind: ProfileKind,
    pub start: Option<ProfileLine>,
    pub end: Option<ProfileLine>,
    pub details: Vec<ProfileRow>,
    pub focus: Vec<ProfileRow>,
    pub agent_note: Option<ProfileLine>,
    pub facts: Vec<ProfileLine>,
    pub related: Vec<ProfileRelated>,
    pub related_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub transcript: Option<Vec<ProfileTranscriptSegment>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ProfileKind {
    Person,
    Meeting,
    Task,
}

/// The opening context and the fields the agent may select are the widget
/// contract's; profiles use them as they are.
pub use cynosure_contract::widget::{ProfileContext, ProfileField};

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProfileRow {
    pub field: ProfileField,
    pub value: ProfileLine,
}

#[derive(Serialize, TS)]
pub struct ProfileIdentity {
    pub id: String,
}
