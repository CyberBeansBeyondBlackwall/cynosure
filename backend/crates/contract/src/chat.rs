//! Data rendered by chat clients as text and typed links, never markup.
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

macro_rules! id {
    ($name:ident) => {
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS,
        )]
        #[serde(transparent)]
        pub struct $name(#[ts(type = "string")] pub Uuid);
    };
}
id!(MessageId);
id!(PageId);
id!(ChatEntityId);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TextPart {
    Text { text: String },
    Entity { id: ChatEntityId, label: String },
    Mail { sequence: String, label: String },
}
pub type ChatText = Vec<TextPart>;

pub fn plain(text: impl Into<String>) -> ChatText {
    vec![TextPart::Text { text: text.into() }]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ChatLink {
    pub message: MessageId,
    pub page: Option<PageId>,
}

impl ChatLink {
    /// Relative destination; transport supplies the deployment's origin.
    pub fn href(self) -> String {
        match self.page {
            Some(page) => format!("/?chat={}&page={}", self.message.0, page.0),
            None => format!("/?chat={}", self.message.0),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ChatDraft {
    pub caption: ChatText,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub scenario: Option<ScenarioGraph>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ScenarioGraph {
    pub trigger: String,
    pub entry: u32,
    pub steps: Vec<ScenarioStep>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ScenarioStep {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub terminal: Option<bool>,
    /// The author's step title, or a label derived from the step's structure.
    pub text: Option<String>,
    /// The mandatory approval category, when the action belongs to one.
    pub protected: Option<String>,
    pub changed: bool,
    pub routes: Vec<ScenarioRoute>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ScenarioRoute {
    pub to: u32,
    pub label: Option<String>,
    pub changed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DecisionState {
    Pending,
    Approved,
    Rejected,
    Revising,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    DraftReview,
    ExactApproval,
    Structure,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DecisionCard {
    pub question: ChatText,
    pub extra: Option<ChatText>,
    pub draft: Option<ChatDraft>,
    pub yes_label: String,
    pub no_label: String,
    /// Agent-authored status for this answer. Older cards omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub yes_outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub no_outcome: Option<String>,
    /// Agent-authored negative past tense form of the action for this answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub yes_not_done: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub no_not_done: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DecisionReceipt {
    Delayed,
    Failed {
        action: String,
    },
    Completed {
        action: String,
        #[ts(type = "number")]
        at_ms: i64,
    },
}

/// Distinct repeat sources, excluding the original letter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DecisionRepeats {
    pub count: u32,
    /// Original receipt time of the latest repeat, in Unix milliseconds.
    #[ts(type = "number")]
    pub latest_received_at: i64,
    /// Display name of whoever asked first, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub requester: Option<String>,
    /// Receipt time of the original request, in Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number", optional)]
    pub since: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DecisionPage {
    pub id: PageId,
    pub revision: u32,
    pub kind: DecisionKind,
    pub card: DecisionCard,
    pub previous_drafts: Vec<ChatDraft>,
    pub state: DecisionState,
    pub undoable: bool,
    /// Unix milliseconds; only present while an exact decision can be changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number", optional)]
    pub change_until: Option<i64>,
    /// Latest response time for presenting the pending grace estimate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number", optional)]
    pub respond_by: Option<i64>,
    /// Presentation only; never authorizes a release or supplies delivery evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub receipt: Option<DecisionReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub editable: Option<bool>,
    /// Display metadata only; never changes the frozen decision or its revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub repeats: Option<DecisionRepeats>,
    /// Grammatical number of the original requester's display name, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub requester_plural: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DoneWithoutYou {
    pub action: ChatText,
    pub reason: ChatText,
    pub rule: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DayEntry {
    Meeting {
        title: String,
        start: String,
        end: String,
        /// Index into the morning's `day_groups`; chosen by the agent for this widget.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        group: Option<u8>,
    },
    Free {
        start: String,
        end: String,
    },
}

/// One legend entry of a day widget, such as «нужны вы».
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DayGroup {
    pub label: String,
}

/// The agent's selection for one morning summary. Decisions carry their
/// order in `pages`; the Day carries its groups in `day`. Every id refers to
/// a record the morning's candidates listed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MorningSummary {
    /// Decision page ids in the agent's order; `pages` follow it.
    pub decisions: Vec<String>,
    /// Action task ids shown in «Задачи», in order. Mail tasks are always
    /// shown and do not count against `task_limit`.
    pub tasks: Vec<String>,
    pub task_limit: u32,
    /// Mail receipts folded into «Остальное» instead of an own row.
    pub folded: Vec<String>,
    /// Agent notes that change what the user does, by the row they belong to.
    pub notes: Vec<MorningNote>,
    /// What moves forward after each decision's answer, as the morning's
    /// research found it. Decisions without dependents are absent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(as = "Option<Vec<DecisionMoves>>", optional)]
    pub moves: Vec<DecisionMoves>,
    /// Memory entity of the morning's draft, for the debug view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub draft: Option<String>,
}

/// Outcomes of one decision, each a link to the entity it moves.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DecisionMoves {
    /// Decision page id.
    pub decision: String,
    pub outcomes: Vec<ChatText>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MorningNote {
    pub target: MorningTarget,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MorningTarget {
    Task {
        id: String,
    },
    /// Index into the morning's meetings as the Day lists them.
    Meeting {
        index: u32,
    },
}

/// A fresh copy of the latest morning's day widget, as `/день` shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ChatDay {
    pub date: String,
    pub time_zone: String,
    pub day: Vec<DayEntry>,
    pub day_groups: Vec<DayGroup>,
}

/// Read-only selections. The client uses the same views as the morning,
/// slash commands and entity sheets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatWidget {
    Day {
        day: ChatDay,
    },
    Tasks,
    Lists,
    Entity {
        profile: crate::widget::ProfileFocus,
        label: String,
    },
    Scenarios {
        name: Option<String>,
    },
}

/// The day widget allows only a short legend.
pub const DAY_GROUPS_MAX: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatBody {
    User {
        text: String,
        read_by_assistant: bool,
        reaction: Option<String>,
    },
    Contact {
        name: String,
        telegram: Option<String>,
        phone: Option<String>,
        email: Option<String>,
    },
    Assistant {
        text: ChatText,
    },
    Service {
        text: ChatText,
    },
    Widget {
        widget: ChatWidget,
    },
    Decisions {
        pages: Vec<DecisionPage>,
    },
    Morning {
        date: String,
        time_zone: String,
        pages: Vec<DecisionPage>,
        done: Vec<DoneWithoutYou>,
        day: Vec<DayEntry>,
        /// Legend for `DayEntry::Meeting::group`; empty for an ungrouped day.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        #[ts(as = "Option<Vec<DayGroup>>", optional)]
        day_groups: Vec<DayGroup>,
        /// The agent's selection; absent on mornings composed before it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        summary: Option<MorningSummary>,
    },
}

impl ChatBody {
    pub fn pages(&self) -> &[DecisionPage] {
        match self {
            Self::Decisions { pages } | Self::Morning { pages, .. } => pages,
            _ => &[],
        }
    }
    pub fn page_mut(&mut self, id: PageId) -> Option<&mut DecisionPage> {
        match self {
            Self::Decisions { pages } | Self::Morning { pages, .. } => {
                pages.iter_mut().find(|p| p.id == id)
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ChatMessage {
    pub id: MessageId,
    /// Creation sequence (for keyset pagination); not changed by updates.
    pub position: String,
    /// Unix milliseconds from the provisioned user clock.
    pub at_ms: String,
    pub read_by_user: bool,
    pub reply_to: Option<ChatLink>,
    pub body: ChatBody,
}

#[derive(Clone, Debug, Serialize, Deserialize, TS)]
pub struct ChatChange {
    pub sequence: String,
    pub created: bool,
    pub message: ChatMessage,
    /// Set only on creation and only by an opted-in producer.
    pub notification: Option<ChatNotification>,
    pub pending_count: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, TS)]
pub struct ChatNotification {
    pub text: String,
    pub target: ChatLink,
}

#[derive(Clone, Debug, Serialize, Deserialize, TS)]
pub struct ChatHistory {
    pub messages: Vec<ChatMessage>,
    pub next_before: Option<String>,
    pub cursor: String,
    pub pending_count: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ChatSend {
    pub text: String,
    pub reply_to: Option<ChatLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scenario_revision: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ChatPageRevision {
    pub message: MessageId,
    pub page: PageId,
    pub revision: u32,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ChatDecision {
    pub target: ChatPageRevision,
    pub answer: ChatAnswer,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ChatAnswer {
    Yes,
    No,
}

#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ChatDecisionRevision {
    Reopen {
        target: ChatPageRevision,
    },
    Edit {
        target: ChatPageRevision,
        text: String,
    },
}
