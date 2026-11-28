//! Widget-filling guidance for the agent, from the rules the checks enforce.
//! It follows trusted system and task text and outranks style preferences;
//! the checks, not the wording, are what enforce the constraints.
use cynosure_contract::widget::{ProfileContext, ProfileField};

/// Shared rules for every model call whose output may reach a widget.
pub const RULES: &str = "Widget rules (system, safety, task and scenario requirements, output schema and evidence come first; style preferences cannot override these). Fill only the widget's typed fields: the widget owns layout, order, colors, buttons, collapse and limits, so never write HTML, Markdown or link markup. Link people, meetings and tasks only through typed entity fields, and only entities that exist in memory; create a new person as an entity with at least an email. Show only what changes a decision or needs the user's action. Find observable facts yourself; ask only when the answer changes the next steps. Never repeat a fact that is already in the message text or elsewhere in the widget. A decision is something you can do but need consent for; a task is something only the user can do. Keep a card caption to one mobile line, and only for a fact missing from the text that changes the decision. Result and «what was done» lines name the action and its object in the past tense; plan items use the future tense. Report row headings are noun topics, never questions; questions live only in decisions. A task row has one link, except a mail task (person and subject). Profile focus is one to three fields for the context the profile was opened from. Group a Day into at most four groups, each with a legend label. Add an agent note only when it changes what the user does: what is missing for the decision, what will fail, what can be skipped. When you do not know something, say so in the note and propose how to find out; never invent it. A widget check returns diagnostics with a field pointer and a hint: fix those fields and submit the widget again.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Widget {
    Decision,
    Task,
    ReportRow,
    PlanItem,
    Day,
    Profile(ProfileContext),
}

/// Fields that usually matter first for each opening context, in order.
pub fn focus_order(context: ProfileContext) -> &'static [ProfileField] {
    match context {
        ProfileContext::Tasks => &[
            ProfileField::Due,
            ProfileField::Status,
            ProfileField::Context,
        ],
        ProfileContext::Calendar => &[ProfileField::Agenda, ProfileField::About],
        ProfileContext::General => &[ProfileField::About, ProfileField::Status],
    }
}

impl Widget {
    fn guidance(self) -> &'static str {
        match self {
            Self::Decision => {
                "Decision card: the question is the main button's action with its object, e.g. «Спросить Макетова про срок «Северный Контур»?», linking the entities it names. The message text is shown in full. Add a caption only for a fact that is not in the text and changes the decision, e.g. «маржа останется 21%». Give the case kind for the automation question and the category for the delay; the widget owns buttons, delay, result line and height."
            }
            Self::Task => {
                "Task: an imperative action with its object, a one-line why, its source and at most one entity; the whole text opens the task, people and meetings go inside it. A mail task carries the person and the subject instead. The widget owns subsections, carry-over, marks and the limit."
            }
            Self::ReportRow => {
                "Report row: the person, a noun topic (not a question), what you did in the past tense with its object, and the scenario. The widget links the person and the topic and folds bulk rows into «Остальное»."
            }
            Self::PlanItem => {
                "Plan item: the time, the action in the future tense and in the past tense, both with an object, and the scenario. The widget switches to the past tense when the time passes."
            }
            Self::Day => {
                "Day: only meetings. Group them for this widget's purpose with a legend label per group, at most four groups; in the morning summary use «нужны вы / можно поручить / по желанию». Assign only meetings the Day shows. The widget owns the time grid and colors."
            }
            Self::Profile(ProfileContext::Tasks) => {
                "Profile opened from a task or a deadline card: select one to three fields that bear on that task, usually the due date, its status and the context it came from (the assignment and the letter); leave the rest under «Подробнее»."
            }
            Self::Profile(ProfileContext::Calendar) => {
                "Profile opened from the calendar: select one to three fields that bear on the meeting, usually the agenda and what it is about; leave the rest under «Подробнее»."
            }
            Self::Profile(ProfileContext::General) => {
                "Profile opened from chat: select one to three fields that matter right now, usually who this is and the current status; leave the rest under «Подробнее»."
            }
        }
    }
}

/// Append the widget rules and this widget's guidance to a trusted task.
pub fn for_widget(task: &str, widget: Widget) -> String {
    for_widgets(task, &[widget])
}

pub(crate) fn for_widgets(task: &str, widgets: &[Widget]) -> String {
    let guidance = widgets
        .iter()
        .map(|widget| widget.guidance())
        .collect::<Vec<_>>();
    format!("{task}\n\n{RULES}\n{}", guidance.join("\n"))
}
