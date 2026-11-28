use std::{collections::BTreeMap, sync::Arc};

use cynosure_contract::{
    chat::{ChatBody, ChatEntityId, MessageId, TextPart, plain},
    slot::MemoryEdit,
    types::{EntityId, Value},
};
use cynosure_memory_store::{ChatEdit, Error, MemoryReader, SlotEvent, SlotEventKind};

use crate::{Result, UserHost};

pub(super) async fn apply(
    host: &Arc<UserHost>,
    id: MessageId,
    text: &str,
    edit: MemoryEdit,
) -> Result<ChatBody> {
    let memory = host.memory.clone();
    let text = text.to_owned();
    tokio::task::spawn_blocking(move || match memory.apply_chat_edit(id, &text, edit) {
        Ok(ChatEdit::Applied(events)) => confirmation(&memory.reader(), events),
        Ok(ChatEdit::Clarify) => Ok(reply(
            "Уточните, пожалуйста, о ком или о какой записи речь.",
        )),
        Err(Error::Invalid(_) | Error::Slot(_)) => Ok(reply(
            "Не удалось сохранить изменение. Уточните поле и новое значение.",
        )),
        Err(error) => Err(error.into()),
    })
    .await?
}

fn reply(text: &str) -> ChatBody {
    ChatBody::Assistant { text: plain(text) }
}

pub(super) fn confirmation(reader: &MemoryReader, events: Vec<SlotEvent>) -> Result<ChatBody> {
    let mut changes = BTreeMap::new();
    let mut entity = None;
    let mut created = false;
    for event in events {
        match event.kind {
            SlotEventKind::Create { entity: id } => {
                created = true;
                entity = Some(id);
            }
            SlotEventKind::AddTag { entity: id, tag } => {
                let tag_entity = reader.slot_entity(&tag)?;
                let tag_slot = tag_entity.as_ref().and_then(|e| e.slots.get("memory.Tag"));
                if let Some(Value::Record(fields)) = tag_slot.map(|s| &s.slot.value) {
                    let label = format_value(reader, &fields["label"])?;
                    let pending = matches!(&fields["status"], Value::Sum { variant, .. } if variant == "phantom");
                    let suffix = if pending {
                        " (ожидает одобрения)"
                    } else {
                        ""
                    };
                    changes.insert(format!("тег «{label}»"), format!("{label}{suffix}"));
                }
                entity = Some(id);
            }
            SlotEventKind::Set {
                entity: id,
                ref slot,
                ..
            } if slot.type_id.0 != "memory.Tag" => {
                entity = Some(id);
                for delta in event.changes {
                    let Some(after) = delta.after else { continue };
                    let before = delta.before.as_ref().map(|entry| &entry.slot.value);
                    let name = delta.name.as_str();
                    match after.slot.value {
                        Value::Record(fields) => {
                            let old = match before {
                                Some(Value::Record(fields)) => Some(fields),
                                _ => None,
                            };
                            for (key, value) in fields {
                                if old.and_then(|fields| fields.get(&key)) != Some(&value) {
                                    changes.insert(
                                        format!("{name}.{key}"),
                                        format_value(reader, &value)?,
                                    );
                                }
                            }
                        }
                        value => {
                            changes.insert(name.to_owned(), format_value(reader, &value)?);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let Some(entity) = entity else {
        return Ok(reply("В памяти ничего не изменилось."));
    };
    let name = label(reader, &entity)?;
    let heading = if created {
        "Создано: "
    } else {
        "Обновлено: "
    };
    let values = changes
        .into_iter()
        .map(|(field, value)| format!("{field} — {value}"))
        .collect::<Vec<_>>()
        .join(", ");
    Ok(ChatBody::Assistant {
        text: vec![
            TextPart::Text {
                text: heading.into(),
            },
            TextPart::Entity {
                id: ChatEntityId(entity.0.parse()?),
                label: name,
            },
            TextPart::Text {
                text: format!(" · {values}"),
            },
        ],
    })
}

fn label(reader: &MemoryReader, id: &EntityId) -> Result<String> {
    let Some(entity) = reader.slot_entity(id)? else {
        return Ok(id.0.clone());
    };
    if let Some(slot) = entity.slots.get("label")
        && let Value::Text(label) = &slot.slot.value
    {
        return Ok(label.clone());
    }
    for (kind, field) in [
        ("Person", "name"),
        ("ProfileMeeting", "title"),
        ("Task", "title"),
        ("ProfileMailbox", "email"),
    ] {
        for slot in entity
            .slots
            .values()
            .filter(|entry| entry.slot.type_id.0 == kind)
        {
            if let Value::Record(fields) = &slot.slot.value
                && let Some(Value::Text(label)) = fields.get(field)
                && !label.trim().is_empty()
            {
                return Ok(label.clone());
            }
        }
    }
    Ok(id.0.clone())
}

fn format_value(reader: &MemoryReader, value: &Value) -> Result<String> {
    let text = match value {
        Value::Text(text) | Value::Time(text) => {
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        }
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::EntityRef(id) => label(reader, id)?,
        Value::List(items) | Value::Tuple(items) => items
            .iter()
            .map(|item| format_value(reader, item))
            .collect::<Result<Vec<_>>>()?
            .join(", "),
        Value::Optional(Some(value)) => format_value(reader, value)?,
        Value::Optional(None) => "пусто".into(),
        _ => serde_json::to_string(value)?,
    };
    Ok(if text.is_empty() {
        "пусто".into()
    } else {
        text
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cynosure_contract::{
        chat::{ChatLink, ChatSend},
        slot::{Slot, SlotChange, SlotEdit},
        think::Think,
    };
    use cynosure_llm_client::{
        MemoryThink, MemoryTool, ModelStep, Step, StepFuture, ToolCall, ToolMode, ToolTurn,
    };

    use crate::{DemoClock, NoModel, UserStorage};

    struct EditModel(MemoryEdit);

    impl ModelStep for EditModel {
        fn step<'a>(
            &'a self,
            _: &'a cynosure_contract::think::ThinkRequest,
            history: &'a [ToolTurn],
            mode: ToolMode,
        ) -> StepFuture<'a> {
            Box::pin(async move {
                assert!(history.is_empty());
                assert_eq!(mode, ToolMode::Allow);
                Ok(Step::Calls(vec![ToolCall {
                    id: "edit".into(),
                    tool: MemoryTool::EditMemory(self.0.clone()),
                }]))
            })
        }
    }

    const NEW_ROLE: &str = "Руководит e-commerce";
    const LIDIA: &str = "Лидия Макетова";

    fn seed(host: &UserHost, name: &str) -> Result<EntityId> {
        let entity = host.memory.reserve_entity("test", name)?;
        host.memory.put_source("test", "Synthetic people")?;
        host.memory.apply_trusted_slot(
            "test",
            SlotChange::Set {
                entity: entity.clone(),
                name: "person".try_into()?,
                slot: Slot {
                    type_id: "Person".into(),
                    value: Value::Record(
                        [
                            ("name".into(), Value::Text(name.into())),
                            ("position".into(), Value::Text("Менеджер".into())),
                            ("role_for_leader".into(), Value::Text("Коллега".into())),
                            ("reports_to".into(), Value::Text("Директор".into())),
                        ]
                        .into(),
                    ),
                },
            },
        )?;
        Ok(entity)
    }

    fn edit(subject: &str) -> MemoryEdit {
        MemoryEdit {
            subject: subject.into(),
            create: false,
            label: None,
            slots: vec![SlotEdit {
                name: "person".try_into().unwrap(),
                type_id: "Person".into(),
                field: Some("position".into()),
                value: Value::Text(NEW_ROLE.into()),
            }],
            tags: vec![],
        }
    }

    fn send(host: &UserHost, text: &str) -> Result<MessageId> {
        Ok(host
            .chat
            .send(
                0,
                ChatSend {
                    text: text.into(),
                    reply_to: None,
                    scenario_revision: None,
                },
            )?
            .unwrap()
            .id)
    }

    fn model(host: &UserHost, edit: MemoryEdit) -> Result<MemoryThink> {
        Ok(MemoryThink::open(
            Arc::new(EditModel(edit)),
            host.memory.reader(),
            3,
        )?)
    }

    fn host(db: &tempfile::TempDir) -> Result<Arc<UserHost>> {
        let storage =
            UserStorage::new(db.path().join("chat.sqlite"), Arc::new(DemoClock::Fixed(0)))?;
        UserHost::open(&storage, Arc::new(NoModel), |_| Ok(()))
    }

    #[tokio::test]
    async fn chat_updates_existing_person_and_confirms_the_committed_delta() -> Result<()> {
        let db = tempfile::tempdir()?;
        let host = host(&db)?;
        let entity = seed(&host, LIDIA)?;
        let text = "Лидия Макетова теперь руководит e-commerce";
        let message = send(&host, text)?;
        let model = model(&host, edit(LIDIA))?;
        assert!(super::super::replies::step(&host, &model).await?);

        let reader = host.memory.reader();
        let [event] = reader.chat_events(message)?.try_into().unwrap();
        assert_eq!(event.source, format!("chat:{}", message.0));
        assert_eq!(reader.source(&event.source)?.as_deref(), Some(text));
        let person = reader.slot_entity(&entity)?.unwrap();
        let Value::Record(fields) = &person.slots["person"].slot.value else {
            panic!("expected person record")
        };
        assert_eq!(fields["position"], Value::Text(NEW_ROLE.into()));
        assert_eq!(fields["role_for_leader"], Value::Text("Коллега".into()));
        assert_eq!(reader.slot_history(&entity, 0, 10)?[1], event);

        let reply = &host.chat.history(None, 1)?.messages[0];
        assert_eq!(
            reply.reply_to,
            Some(ChatLink {
                message,
                page: None
            })
        );
        assert_eq!(
            reply.body,
            ChatBody::Assistant {
                text: vec![
                    TextPart::Text {
                        text: "Обновлено: ".into()
                    },
                    TextPart::Entity {
                        id: ChatEntityId(entity.0.parse()?),
                        label: LIDIA.into()
                    },
                    TextPart::Text {
                        text: format!(" · person.position — {NEW_ROLE}")
                    },
                ],
            }
        );
        assert!(!super::super::replies::step(&host, &NoModel).await?);
        Ok(())
    }

    #[tokio::test]
    async fn ambiguous_chat_subject_asks_without_writing() -> Result<()> {
        let db = tempfile::tempdir()?;
        let host = host(&db)?;
        let first = seed(&host, "Роман Примеров")?;
        let second = seed(&host, "Роман Чернов")?;
        let message = send(&host, "Роман теперь руководит e-commerce")?;
        let model = model(&host, edit("Роман"))?;
        assert!(super::super::replies::step(&host, &model).await?);
        let reader = host.memory.reader();
        assert!(reader.chat_events(message)?.is_empty());
        for entity in [first, second] {
            assert_eq!(reader.slot_history(&entity, 0, 10)?.len(), 1);
        }
        assert_eq!(
            host.chat.history(None, 1)?.messages[0].body,
            reply("Уточните, пожалуйста, о ком или о какой записи речь.")
        );
        Ok(())
    }

    #[tokio::test]
    async fn batch_reuses_tag_rules_and_replays_without_writing_again() -> Result<()> {
        let db = tempfile::tempdir()?;
        let host = host(&db)?;
        let lidia = seed(&host, LIDIA)?;
        let roman = seed(&host, "Роман Примеров")?;
        let text = "Лидия Макетова теперь руководит e-commerce, работает с Романом Примеровым, тег e-commerce";
        let message = send(&host, text)?;
        let mut plan = edit(LIDIA);
        plan.label = Some(LIDIA.into());
        plan.slots.push(SlotEdit {
            name: "colleague".try_into()?,
            type_id: "EntityRef".into(),
            field: None,
            value: Value::EntityRef(roman.clone()),
        });
        plan.tags.push("e-commerce".into());
        let reader = host.memory.reader();
        let model = model(&host, plan.clone())?;
        // The ordinary model entry point has no edit tool.
        use cynosure_contract::{
            channel::{InvocationId, InvocationRef, RunId},
            think::{ThinkRequest, ThinkSpec},
            types::Type,
        };
        assert!(
            model
                .think(ThinkRequest {
                    assistant_name: None,
                    invocation: InvocationRef {
                        run: RunId("test".into()),
                        invocation: InvocationId("test".into())
                    },
                    spec: ThinkSpec {
                        task: "test".into(),
                        inputs: Default::default(),
                        response: Type::Text,
                        effort: None
                    },
                    inputs: Default::default(),
                })
                .await
                .is_err()
        );
        assert!(super::super::replies::step(&host, &model).await?);
        let events = reader.chat_events(message)?;
        assert_eq!(events.len(), 5);
        assert_eq!(
            reader
                .slot_links(&lidia, 10)?
                .iter()
                .filter(|link| link.target == roman)
                .count(),
            1
        );
        assert!(reader.approved_tags(None, 10)?.is_empty());
        assert_eq!(reader.phantom_tags(None, 10)?.len(), 1);
        let ChatEdit::Applied(retry) = host.memory.apply_chat_edit(message, text, plan)? else {
            panic!("expected the original receipt")
        };
        assert_eq!(retry, events);
        Ok(())
    }
}
