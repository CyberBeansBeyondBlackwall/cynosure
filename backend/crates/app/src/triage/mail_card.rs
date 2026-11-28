//! Agent-authored presentation of a mail decision. Executor inputs stay frozen.
use cynosure_contract::{
    chat::{ChatEntityId, ChatText, DecisionPage, TextPart, plain},
    types::Type,
};
use cynosure_llm_client::FinalRejection;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::widget_checks::{self, Entities};

pub(crate) const PROMPT: &str = "
For a mail card, write a question the manager can scan at 390 px in at most two lines.
Use at most 60 characters total, including spaces and the final question mark. Start with a Russian infinitive. Name only the action the main button agrees to and its concrete object. Use one clause. Avoid generic review titles like «Проверить письмо?».
Keep a short date, amount or name in the question only when it identifies the action or its object. Put supporting amounts, dates, deliverables and scope in the visible message. Default to null for caption. Use it only for a decision-relevant fact missing from both the question and the visible message, short enough for one grey line.
Examples:
• Согласовать оффер Сергею К.?
• Подтвердить «Ромашка-Ритейл» запуск до 25 декабря?
• Поручить Ольге КП для «ТехноСтроя»?
• Выступить на конференции 18 февраля?
• Согласовать отпуск Ирины Т. 20–30 декабря?
• Перенести 600 тыс. ₽ с маркетинга на партнёров?
• Сдвинуть тезисы к совету директоров на 15 декабря?
• Разобрать жалобу «ТехноСтроя» на планёрке?
• Дать Сергею К. доступ к CRM?
Return question as ordered parts. They concatenate exactly, so preserve spaces and punctuation at part boundaries. Link inflected names of relevant people, meetings or tasks by their exact observed memory IDs. Use null for entity when no matching entity was observed.
Set requester_plural to the grammatical number of the displayed original sender. Use true for «Организаторы конференции» and false for singular people or «Команда проекта».
Write yes_outcome and no_outcome in Russian for the two answers. Each is one plain-text phrase, at most 30 characters including spaces. For an action the workflow will actually carry out, use the assistant's first-person future tense, for example «Выдам доступ» for granting access or «Откажу Сергею» if the workflow will send a refusal. Give neither a time nor punctuation at the end. Use «Принято» or «Отклонено» if the answer only records a decision or the workflow does not establish an action for that answer. A request in a letter does not establish what the workflow will do. Leave out wording already in the question, including its infinitive, and any operational boilerplate.
For each outcome that promises an action, write its matching yes_not_done or no_not_done phrase for a standalone delay notice. Use the assistant's first-person negative past tense and name the action and its object, e.g. «Ещё не выдал доступ» or «Ещё не перенёс 600 тыс. ₽». Use at most 60 characters, without the reason, timing, or final punctuation. Set the field to null when the outcome is «Принято» or «Отклонено».
Before returning, count the characters in each joined question and shorten any over 60. Check that each question contains one clause and any caption adds a new fact.";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MailCard {
    pub question: Vec<Part>,
    pub caption: Option<String>,
    pub requester_plural: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yes_outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yes_not_done: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_not_done: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Part {
    pub text: String,
    pub entity: Option<Uuid>,
}

pub(crate) fn schema() -> Type {
    let optional_text = || Type::Optional(Box::new(Type::Text));
    let part = Type::Record(
        [
            ("text".into(), Type::Text),
            ("entity".into(), optional_text()),
        ]
        .into(),
    );
    Type::Optional(Box::new(Type::Record(
        [
            ("question".into(), Type::List(Box::new(part))),
            ("caption".into(), optional_text()),
            ("requester_plural".into(), Type::Bool),
            ("yes_outcome".into(), Type::Text),
            ("no_outcome".into(), Type::Text),
            ("yes_not_done".into(), optional_text()),
            ("no_not_done".into(), optional_text()),
        ]
        .into(),
    )))
}

pub(crate) fn reject() -> FinalRejection {
    FinalRejection {
        code: "invalid_mail_card",
        feedback: Some(PROMPT.into()),
    }
}

impl MailCard {
    pub(crate) fn question(&self) -> ChatText {
        self.question
            .iter()
            .map(|part| match part.entity {
                Some(id) => TextPart::Entity {
                    id: ChatEntityId(id),
                    label: part.text.clone(),
                },
                None => TextPart::Text {
                    text: part.text.clone(),
                },
            })
            .collect()
    }

    pub(crate) fn diagnostics(
        &self,
        entities: &dyn Entities,
        message: &str,
    ) -> crate::Result<Vec<cynosure_contract::widget::WidgetDiagnostic>> {
        let caption = self.caption.as_ref().map(plain);
        let question = self.question();
        let mut issues = widget_checks::mail_card(entities, &question, caption.as_ref(), message)?;
        for issue in &mut issues {
            if issue.pointer.starts_with("/card/extra") {
                issue.pointer = "/card/caption".into();
            } else if let Some(path) = issue.pointer.strip_suffix("/label") {
                issue.pointer = format!("{path}/text");
            } else if let Some(path) = issue.pointer.strip_suffix("/id") {
                issue.pointer = format!("{path}/entity");
            }
        }
        issues.extend(widget_checks::decision_outcomes(
            &question,
            self.yes_outcome.as_deref(),
            self.no_outcome.as_deref(),
        ));
        issues.extend(widget_checks::decision_not_done(
            &question,
            [self.yes_outcome.as_deref(), self.no_outcome.as_deref()],
            [self.yes_not_done.as_deref(), self.no_not_done.as_deref()],
        ));
        Ok(issues)
    }

    pub(crate) fn apply(&self, page: &mut DecisionPage) {
        page.card.question = self.question();
        page.card.extra = self.caption.as_ref().map(plain);
        page.card.yes_outcome = self.yes_outcome.as_deref().map(|s| s.trim().into());
        page.card.no_outcome = self.no_outcome.as_deref().map(|s| s.trim().into());
        page.card.yes_not_done = self.yes_not_done.as_deref().map(|s| s.trim().into());
        page.card.no_not_done = self.no_not_done.as_deref().map(|s| s.trim().into());
        page.requester_plural = Some(self.requester_plural);
    }
}

pub(crate) fn reject_diagnostics(
    code: &'static str,
    issues: &[cynosure_contract::widget::WidgetDiagnostic],
) -> FinalRejection {
    FinalRejection {
        code,
        feedback: Some(
            format!(
                "\nReturn a complete replacement answer that meets the original schema and includes every required item. Correct these fields in that answer:\n{}",
                issues
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("\n")
            )
            .into(),
        ),
    }
}

#[cfg(test)]
pub(crate) fn fixture_card(question: Option<&str>) -> cynosure_contract::types::Value {
    use cynosure_contract::types::Value;
    Value::Optional(question.map(|question| {
        let part = Value::Record(
            [
                ("text".into(), Value::Text(question.into())),
                ("entity".into(), Value::Optional(None)),
            ]
            .into(),
        );
        Box::new(Value::Record(
            [
                ("question".into(), Value::List(vec![part])),
                ("caption".into(), Value::Optional(None)),
                ("requester_plural".into(), Value::Bool(false)),
                ("yes_outcome".into(), Value::Text("Принято".into())),
                ("no_outcome".into(), Value::Text("Отклонено".into())),
                ("yes_not_done".into(), Value::Optional(None)),
                ("no_not_done".into(), Value::Optional(None)),
            ]
            .into(),
        ))
    }))
}
