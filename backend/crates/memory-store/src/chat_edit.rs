//! Commit one chat message's edits as a batch of ordinary memory events.
use cynosure_contract::{
    chat::MessageId,
    slot::{MemoryEdit, Slot, SlotEdit, SlotName},
    types::{EntityId, Value},
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::{
    Error, MemoryReader, MemoryStore, Result, SlotEvent, SlotEventKind, slots, structure,
    write::{Authority, mint, put_source},
};

pub enum ChatEdit {
    Clarify,
    Applied(Vec<SlotEvent>),
}

impl MemoryReader {
    pub fn chat_events(&self, message: MessageId) -> Result<Vec<SlotEvent>> {
        self.0.read_tx(|db| events(db, &source(message)))
    }
}

impl MemoryStore {
    pub fn apply_chat_edit(
        &self,
        message: MessageId,
        text: &str,
        edit: MemoryEdit,
    ) -> Result<ChatEdit> {
        self.write_tx(|db| {
            let source = source(message);
            let previous = events(db, &source)?;
            if !previous.is_empty() {
                return Ok(ChatEdit::Applied(previous));
            }
            let subject = edit.subject.trim().to_lowercase();
            let message_text = text.to_lowercase();
            if !one_line(&subject)
                || !message_text.match_indices(&subject).any(|(start, _)| {
                    message_text[..start]
                        .chars()
                        .next_back()
                        .is_none_or(|c| !c.is_alphanumeric())
                })
            {
                return Ok(ChatEdit::Clarify);
            }
            let matches = subjects(db, &subject)?;
            let entity = match matches.as_slice() {
                [id] if !edit.create => id.clone(),
                [] if edit.create && edit.label.is_some() => mint(db)?,
                _ => return Ok(ChatEdit::Clarify),
            };

            put_source(db, &source, text)?;
            if edit.create {
                self.append(
                    db,
                    &source,
                    &SlotEventKind::Create {
                        entity: entity.clone(),
                    },
                    None,
                )?;
            }
            if let Some(label) = edit.label {
                let label = label.trim();
                if !one_line(label) {
                    return Err(Error::Invalid("expected a short, single-line entity label"));
                }
                self.set_chat_slot(
                    db,
                    &source,
                    &entity,
                    SlotEdit {
                        name: "label".try_into().expect("label slot"),
                        type_id: "Text".into(),
                        field: None,
                        value: Value::Text(label.into()),
                    },
                )?;
            }
            for slot in edit.slots {
                if slot.name.as_str() == "label" {
                    return Err(Error::Invalid(
                        "use the label argument for the entity label",
                    ));
                }
                self.set_chat_slot(db, &source, &entity, slot)?;
            }
            for tag in edit.tags {
                if !one_line(tag.trim()) {
                    return Err(Error::Invalid("expected a short, single-line tag label"));
                }
                structure::mark_chat_tag(self, db, &source, &entity, tag.trim())?;
            }
            Ok(ChatEdit::Applied(events(db, &source)?))
        })
    }

    fn set_chat_slot(
        &self,
        db: &Connection,
        source: &str,
        entity: &EntityId,
        edit: SlotEdit,
    ) -> Result<()> {
        let old = read_slot(db, entity, &edit.name)?;
        let value = if let Some(field) = edit.field {
            match &old {
                Some(Slot {
                    type_id,
                    value: Value::Record(fields),
                }) if type_id == &edit.type_id && fields.contains_key(&field) => {
                    let mut fields = fields.clone();
                    fields.insert(field, edit.value);
                    Value::Record(fields)
                }
                _ => {
                    return Err(Error::Invalid(
                        "expected an existing record field of the given type",
                    ));
                }
            }
        } else {
            edit.value
        };
        let slot = Slot {
            type_id: edit.type_id,
            value,
        };
        if old.as_ref() != Some(&slot) {
            let change = SlotEventKind::Set {
                entity: entity.clone(),
                name: edit.name,
                slot,
            };
            self.validate_change(db, &change, Authority::Ordinary)?;
            self.append(db, source, &change, None)?;
        }
        Ok(())
    }
}

fn one_line(text: &str) -> bool {
    !text.is_empty() && text.chars().count() <= 120 && !text.chars().any(char::is_control)
}

fn source(message: MessageId) -> String {
    format!("chat:{}", message.0)
}

fn events(db: &Connection, source: &str) -> Result<Vec<SlotEvent>> {
    let mut stmt = db.prepare(
        "SELECT seq, source, at, change, run, activation, changes
         FROM memory_event WHERE source = ?1 ORDER BY seq",
    )?;
    let mut rows = stmt.query([source])?;
    let mut events = Vec::new();
    while let Some(row) = rows.next()? {
        events.push(slots::event_row(row)?);
    }
    Ok(events)
}

fn read_slot(db: &Connection, entity: &EntityId, name: &SlotName) -> Result<Option<Slot>> {
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT type_id, data FROM memory_slot WHERE entity = ?1 AND name = ?2",
            params![entity.0, name.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    row.map(|(kind, data)| {
        Ok(Slot {
            type_id: kind.as_str().into(),
            value: serde_json::from_str(&data)?,
        })
    })
    .transpose()
}

/// Compare names only. Other slots and sources often mention the same person.
fn subjects(db: &Connection, subject: &str) -> Result<Vec<EntityId>> {
    let mut stmt = db.prepare(
        "SELECT entity, CASE
            WHEN type_id = 'Text' THEN json_extract(data, '$.data')
            WHEN type_id = 'Person' THEN json_extract(data, '$.data.name.data')
            WHEN type_id = 'ProfileMailbox' THEN json_extract(data, '$.data.email.data')
            ELSE json_extract(data, '$.data.title.data')
         END AS label
         FROM memory_slot
         WHERE (type_id = 'Text' AND name = 'label')
            OR type_id IN ('Person', 'ProfileMailbox', 'Task', 'ProfileMeeting')
         ORDER BY entity",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((EntityId(row.get(0)?), row.get::<_, Option<String>>(1)?))
    })?;
    let mut found = Vec::new();
    for row in rows {
        let (id, label) = row?;
        if label.is_some_and(|label| name_matches(&label, subject)) && found.last() != Some(&id) {
            found.push(id);
            if found.len() == 2 {
                break;
            }
        }
    }
    Ok(found)
}

fn name_matches(label: &str, subject: &str) -> bool {
    let label = label.to_lowercase();
    label.match_indices(subject).any(|(start, matched)| {
        label[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric())
            && label[start + matched.len()..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_alphanumeric())
    })
}
