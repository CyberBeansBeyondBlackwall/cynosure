use cynosure_contract::{
    approval::CapabilityApproval,
    channel::{Direction, Payload, StreamKey},
    chat::{ChatBody, TextPart, plain},
    journal::Journal,
    plugin::{NodeKey, NodeRegistration},
    types::{Bindings, Type, Value},
};
use serde::Serialize;
use ts_rs::TS;

use crate::{Result, UserHost, mail};

pub(crate) const NAME: &str = "notify_mail";

pub(crate) fn node() -> NodeKey {
    NodeKey {
        plugin: "web".into(),
        name: NAME.into(),
    }
}

pub(crate) fn registration() -> NodeRegistration {
    NodeRegistration {
        key: node(),
        inputs: [
            ("item".into(), mail::received_schema()),
            ("reason".into(), Type::Text),
        ]
        .into(),
        outputs: Default::default(),
        slot_requirements: vec![],
        approval: CapabilityApproval::NotRequired,
    }
}

#[derive(Serialize, TS)]
pub(crate) struct MailNoticeLetter {
    pub sender: String,
    pub subject: String,
    pub received: String,
    pub body: String,
}

impl MailNoticeLetter {
    fn from_inputs(inputs: &Bindings) -> Result<Self> {
        let Some(Value::Record(item)) = inputs.get("item") else {
            return Err("missing notification mail".into());
        };
        let text = |key| match item.get(key) {
            Some(Value::Text(text)) => Ok(text.as_str()),
            _ => Err("invalid notification mail"),
        };
        let sender = text("from_name")?;
        let subject = text("subject")?;
        let Some(Value::Time(received)) = item.get("received") else {
            return Err("missing mail time".into());
        };
        Ok(Self {
            sender: if sender.trim().is_empty() {
                text("from_email")?.into()
            } else {
                sender.into()
            },
            subject: if subject.trim().is_empty() {
                "Без темы".into()
            } else {
                subject.into()
            },
            received: received.clone(),
            body: text("body")?.into(),
        })
    }
}

pub(super) fn message(sequence: u64, inputs: &Bindings) -> Result<(ChatBody, Option<String>)> {
    let letter = MailNoticeLetter::from_inputs(inputs)?;
    let Some(Value::Text(reason)) = inputs.get("reason") else {
        return Err("missing notification reason".into());
    };
    let compact = |s: &str, max| {
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .filter(|c| !c.is_control())
            .take(max)
            .collect::<String>()
    };
    let summary = format!(
        "{} · {}\n{}",
        compact(&letter.sender, 96),
        compact(&letter.subject, 160),
        compact(reason, 220)
    );
    let mut text = plain(format!("{summary}\n"));
    text.push(TextPart::Mail {
        sequence: sequence.to_string(),
        label: "Открыть письмо".into(),
    });
    Ok((ChatBody::Assistant { text }, Some(summary)))
}

/// Resolve only a published notification in this user's journal. The pinned
/// command already contains the exact mail, including replay-only messages.
pub(crate) async fn letter(host: &UserHost, sequence: u64) -> Result<Option<MailNoticeLetter>> {
    let Some(before) = sequence.checked_sub(1) else {
        return Ok(None);
    };
    if !host.chat.published(&format!("web/{sequence}"))? {
        return Ok(None);
    }
    let stream = StreamKey {
        plugin: node().plugin,
        direction: Direction::Outbound,
    };
    let rows = host.journal.read_after(stream, before, 1).await?;
    match rows.first() {
        Some(row)
            if row.sequence == sequence
                && let Payload::Command { node, inputs, .. } = &row.payload
                && node == NAME =>
        {
            Ok(Some(MailNoticeLetter::from_inputs(inputs)?))
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use cynosure_contract::{
        channel::RunId,
        flow::{Flow, Node, Trigger},
    };
    use cynosure_flow_executor::Start;

    use super::*;
    use crate::{DemoClock, NoModel, UserStorage};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn published_mail_notice_links_to_original_and_has_one_telegram_event() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let storage = UserStorage::new(dir.path().join("state.db"), Arc::new(DemoClock::Fixed(0)))?;
        let host = UserHost::open(&storage, Arc::new(NoModel), |_| Ok(()))?;
        let item = [
            ("id", "synthetic"),
            ("from_email", "sender@example.invalid"),
            ("from_name", "Тестовый отправитель"),
            ("sender_role", ""),
            ("to", "user@example.invalid"),
            ("subject", "Запрос на сегодня"),
            ("body", "Оригинальный текст"),
            ("source", "synthetic"),
        ]
        .map(|(key, text)| (key.into(), Value::Text(text.into())));
        let mut item = Bindings::from(item);
        item.insert(
            "received".into(),
            Value::Time("2026-12-10T08:00:00+03:00".into()),
        );
        let flow = Flow {
            title: None,
            trigger: Trigger::Manual,
            entry: "notify".into(),
            nodes: [(
                "notify".into(),
                Node::Plugin {
                    node: node(),
                    add_approval: false,
                    overrides: vec![],
                },
            )]
            .into(),
            titles: Default::default(),
            control_edges: Default::default(),
            data_edges: vec![],
        };
        let run = RunId("test-mail-notice".into());
        host.start(
            run.clone(),
            flow,
            Start::Manual(
                [
                    ("item".into(), Value::Record(item)),
                    ("reason".into(), Value::Text("Ответ нужен до обеда.".into())),
                ]
                .into(),
            ),
        )
        .await?;
        host.executor.poll(&run, 0).await?;
        let stream = StreamKey {
            plugin: node().plugin,
            direction: Direction::Outbound,
        };
        let commands = host.journal.read_after(stream, 0, 1).await?;
        let sequence = commands[0].sequence;
        assert!(letter(&host, sequence).await?.is_none());

        host.drive_once().await;
        host.drive_once().await;
        let changes = host.chat.changes(0, 20)?;
        let [change]: [_; 1] = changes
            .iter()
            .filter(|change| change.created && change.notification.is_some())
            .collect::<Vec<_>>()
            .try_into()
            .expect("one durable notification");
        let ChatBody::Assistant { text } = &change.message.body else {
            panic!("expected a chat notification");
        };
        assert!(matches!(
            text.last(),
            Some(TextPart::Mail { sequence: linked, .. }) if linked == &sequence.to_string()
        ));
        let notification = change.notification.as_ref().expect("notification event");
        assert_eq!(notification.target.message, change.message.id);
        assert_eq!(
            notification.text,
            "Тестовый отправитель · Запрос на сегодня\nОтвет нужен до обеда."
        );
        assert_eq!(
            letter(&host, sequence).await?.expect("linked letter").body,
            "Оригинальный текст"
        );
        Ok(())
    }
}
