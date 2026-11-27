//! Explicit preferences for local effects; never an ingress for flow approvals.
use cynosure_contract::{chat::ChatLink, types::Value};
use cynosure_plugin_channels::ReceivedCommand;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AutomationCase {
    LocalDeadlineReminder,
}

impl AutomationCase {
    pub(crate) const ID: &str = "local-deadline-reminder-v1";
    pub(crate) const LABEL: &str = "Локальные напоминания при расхождении сроков";

    pub(crate) fn offered(command: &ReceivedCommand, yes: bool) -> Option<Self> {
        // This is a trusted flow's dedicated ask node with an explicit case
        // port. Generic asks, exact approvals, and the confirmation ask do
        // not opt in, regardless of recipient, draft text, or model output.
        (command.node() == crate::assignment_followup::REMINDER_ASK
            && match command.inputs().get("offer_after") {
                Some(Value::Text(side)) => side == "both" || side == if yes { "yes" } else { "no" },
                _ => false,
            }
            && command.inputs().get("automation_case") == Some(&Value::Text(Self::ID.into())))
        .then_some(Self::LocalDeadlineReminder)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AutomationMode {
    Ask,
    Auto,
}

#[derive(Clone, Debug, Serialize, Deserialize, TS)]
pub struct AutomationRule {
    pub case: AutomationCase,
    pub label: String,
    pub mode: AutomationMode,
    pub revision: String,
    pub changed_at_ms: String,
}

#[derive(Debug, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AutomationUpdate {
    Offer {
        target: ChatLink,
        mode: AutomationMode,
    },
    Edit {
        case: AutomationCase,
        revision: String,
        mode: AutomationMode,
    },
}
