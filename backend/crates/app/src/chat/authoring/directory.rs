//! Read only the current, source-backed organization facts in this user's Memory.
use cynosure_contract::{slot::SlotSelector, types::Value};
use cynosure_memory_store::{MemoryReader, SlotEntry, SlotFilter};
use serde::Serialize;

use crate::{Result, demo_import::CONTACT_SLOT};

// Never infer uniqueness from a truncated directory.
const LIMIT: u32 = 128;

#[derive(Default)]
pub(super) struct Directory(Vec<Person>);

struct Person {
    position: String,
    mailbox: Option<String>,
}

#[derive(Serialize)]
pub(super) struct Position<'a> {
    title: &'a str,
    has_unique_mailbox: bool,
}

impl Directory {
    pub(super) fn load(memory: &MemoryReader) -> Result<Self> {
        let ids = memory.find_slots(
            &[SlotFilter {
                selector: SlotSelector {
                    type_id: "Person".into(),
                    name: Some("person".try_into()?),
                },
                value: None,
            }],
            None,
            LIMIT + 1,
        )?;
        if ids.len() > LIMIT as usize {
            return Ok(Self::default());
        }
        let mut people = Vec::new();
        for id in ids {
            let Some(mut entity) = memory.slot_entity(&id)? else {
                continue;
            };
            let Some(person) = entity.slots.remove("person") else {
                continue;
            };
            let Some(position) = imported_field(
                memory,
                person,
                "Person",
                "demo:org_structure.csv:",
                "position",
            )?
            else {
                continue;
            };
            let mailbox = match entity.slots.remove(CONTACT_SLOT) {
                Some(contact) => imported_field(
                    memory,
                    contact,
                    "Contact",
                    "demo:org_structure.csv:",
                    "email",
                )?
                .and_then(|email| mailbox(&email)),
                None => None,
            };
            people.push(Person { position, mailbox });
        }
        Ok(Self(people))
    }

    pub(super) fn positions(&self) -> Vec<Position<'_>> {
        let mut titles: Vec<_> = self
            .0
            .iter()
            .map(|p| p.position.trim())
            .filter(|p| bounded(p))
            .collect();
        titles.sort_unstable();
        titles.dedup();
        titles
            .into_iter()
            .map(|title| Position {
                title,
                has_unique_mailbox: self.resolve(title).is_some(),
            })
            .collect()
    }

    pub(super) fn resolve(&self, title: &str) -> Option<&str> {
        if !bounded(title) {
            return None;
        }
        let title = title.trim().to_lowercase();
        let mut holders = self
            .0
            .iter()
            .filter(|p| p.position.trim().to_lowercase() == title);
        let person = holders.next()?;
        if holders.next().is_some() {
            return None;
        }
        let mailbox = person.mailbox.as_deref()?;
        (self
            .0
            .iter()
            .filter(|p| p.mailbox.as_deref() == Some(mailbox))
            .count()
            == 1)
            .then_some(mailbox)
    }
}

fn imported_field(
    memory: &MemoryReader,
    entry: SlotEntry,
    type_id: &str,
    prefix: &str,
    field: &str,
) -> Result<Option<String>> {
    if entry.slot.type_id.0 != type_id || !entry.source.starts_with(prefix) {
        return Ok(None);
    }
    // A flow cannot supply provenance merely by naming an existing import source.
    if memory
        .slot_event(entry.event)?
        .is_none_or(|event| event.invocation.is_some())
    {
        return Ok(None);
    }
    let Value::Record(mut fields) = entry.slot.value else {
        return Ok(None);
    };
    Ok(match fields.remove(field) {
        Some(Value::Text(value)) => Some(value),
        _ => None,
    })
}

fn bounded(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 240 && !value.chars().any(char::is_control)
}

// Bare mailbox, not a display name or an RFC header. Same case/space semantics
// as the frozen graph; this is not mail-server authentication.
pub(super) fn mailbox(value: &str) -> Option<String> {
    let (local, domain) = value.trim().split_once('@')?;
    let local_ok = local
        .split('.')
        .all(|part| !part.is_empty() && part.chars().all(|c| mailbox_char(c) && c != '@'));
    let domain_ok = domain.split('.').all(|label| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_alphanumeric() || c == '-')
    });
    (bounded(value) && local_ok && domain_ok).then(|| value.trim().to_lowercase())
}

fn mailbox_char(c: char) -> bool {
    c.is_alphanumeric() || ".!#$%&'*+-/=?^_\x60{|}~@".contains(c)
}

pub(super) fn explicitly_named(message: &str, address: &str) -> bool {
    message.split(|c| !mailbox_char(c)).any(|part| {
        // A sentence-ending period is not part of a bare mailbox.
        part.trim_end_matches('.').to_lowercase() == address
    })
}
