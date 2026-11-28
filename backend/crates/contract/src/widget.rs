//! Typed widget fields the agent fills and the diagnostics returned to it.
//! The widget owns layout, order, colors, collapse and limits; these types
//! carry only the agent's selection. Diagnostics go back to the agent, never
//! to the user.
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::chat::ChatEntityId;

/// Where a profile sheet was opened from; it decides which fields matter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ProfileContext {
    #[default]
    General,
    Calendar,
    Tasks,
}

/// A profile field the agent may put on view; everything else stays under
/// «Подробнее».
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ProfileField {
    About,
    Status,
    Due,
    Agenda,
    Context,
}

/// The agent's selection for one profile opening: one to three `focus`
/// fields and an optional note that changes what the user should do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ProfileFocus {
    pub entity: ChatEntityId,
    #[serde(default)]
    pub context: ProfileContext,
    pub focus: Vec<ProfileField>,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum WidgetCode {
    /// HTML, Markdown or code fences in a plain text field.
    Markup,
    /// A caption or subline repeats the heading or the message text.
    RepeatedCaption,
    /// A caption or subline does not fit one line.
    MultilineCaption,
    /// A report row heading is a question.
    QuestionHeading,
    /// A mail heading must ask about a concrete action and its object.
    DecisionQuestion,
    /// A decision outcome is missing, too long, multiline, or repeats the question.
    DecisionOutcome,
    /// A scenario name is missing, too long, or written as an action by the assistant.
    ScenarioTitle,
    /// A result or «what was done» line has no object.
    MissingObject,
    /// A task row carries more than one link.
    TaskLinks,
    /// Profile focus has fewer than one or more than three fields.
    FocusCount,
    /// The same profile field is selected twice.
    FocusDuplicate,
    /// A referenced entity is not in the user's memory.
    UnknownEntity,
    /// A Day grouping has more than four groups.
    TooManyGroups,
    /// A Day group has no legend label, or two groups share one.
    GroupLabel,
    /// A meeting names a group that the legend does not declare, or a legend
    /// group has no meeting.
    GroupAssignment,
    /// A row references a record or entity that is not among the candidates.
    UnknownRecord,
    /// The same record is placed twice.
    DuplicateRecord,
    /// A candidate that must be placed is missing, e.g. a pending decision.
    MissingRecord,
    /// More tasks than the limit; mail tasks do not count.
    TaskLimit,
}

/// A check failure for the agent. `pointer` is an RFC 6901 path into the
/// filled widget, so the agent can fix exactly that field.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WidgetDiagnostic {
    pub code: WidgetCode,
    pub pointer: String,
    pub message: String,
    pub hint: Option<String>,
}

impl std::fmt::Display for WidgetDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.pointer, self.message)?;
        if let Some(hint) = &self.hint {
            write!(f, " Hint: {hint}")?;
        }
        Ok(())
    }
}
