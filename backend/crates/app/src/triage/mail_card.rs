//! Agent-authored presentation of a mail decision. Executor inputs stay frozen.
use cynosure_contract::{
    chat::{ChatEntityId, ChatText, DecisionPage, TextPart, plain},
    types::Type,
};
use cynosure_llm_client::FinalRejection;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::widget_checks::{self, Entities};

pub(crate) const PROMPT: &str = "For the mail card, return question as ordered parts, each with text and an optional entity ID. The parts concatenate exactly, so keep spaces and punctuation at part boundaries. Start with a Russian infinitive and name the concrete action and object the manager is being asked to agree to, e.g. «Согласовать оффер Сергею К.?» or «Согласовать скидку 12% «Ромашка-Ритейл»?». Keep material terms. Never title it «Проверить письмо?» or describe the internal review step. Link the inflected names of relevant people, meetings or tasks using their exact observed memory IDs, and use null when no such entity exists. Caption is optional: one short line with a fact that matters for the decision and is absent from the visible request and the question, otherwise null. requester_plural is the grammatical number of the original sender's display name: true for plurals like «Организаторы конференции», false for singular people or singular organization names like «Команда проекта».";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MailCard {
    pub question: Vec<Part>,
    pub caption: Option<String>,
    pub requester_plural: bool,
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
        ]
        .into(),
    )))
}

pub(crate) fn reject() -> FinalRejection {
    FinalRejection {
        code: "invalid_mail_card",
        feedback: Some(PROMPT),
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

    pub(crate) fn check(
        &self,
        entities: &dyn Entities,
        message: &str,
    ) -> std::result::Result<(), FinalRejection> {
        let caption = self.caption.as_ref().map(plain);
        if widget_checks::mail_card(entities, &self.question(), caption.as_ref(), message)
            .is_ok_and(|issues| issues.is_empty())
        {
            Ok(())
        } else {
            Err(reject())
        }
    }

    pub(crate) fn apply(&self, page: &mut DecisionPage) {
        page.card.question = self.question();
        page.card.extra = self.caption.as_ref().map(plain);
        page.requester_plural = Some(self.requester_plural);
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
            ]
            .into(),
        ))
    }))
}
