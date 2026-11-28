//! Local writes for a validated, durably saved ingestion plan. This module
//! neither authorizes nor dispatches starter actions. The existing triage
//! profile can only authorize exact-match simulated delegation; its journaled
//! outcome, not a plan recommendation, is evidence of an action.

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

use chrono::DateTime;
use cynosure_base_types::ComponentCatalog;
use cynosure_contract::{
    slot::{Slot, SlotChange, SlotSelector},
    types::{Bindings, ComponentDescription, EntityId, Ports, Type, Value},
};
use cynosure_memory_store::{
    MemoryReader, MemoryStore, SlotEntity, SlotEventKind, SlotFieldFilter,
};

use crate::{
    Result, UserHost,
    todo::{Candidate, Selection},
};

pub(crate) const COMPONENT: &str = "IngestedMail";
pub(crate) const SLOT: &str = "ingested_mail";
const NAMESPACE: &str = "ingested-mail";
const TEXT_FIELDS: [&str; 4] = ["source", "mail_id", "subject", "from_email"];
const LINK_KINDS: [&str; 5] = ["sender", "person", "task", "meeting", "letter"];
// The trusted writer has no conditional append API. Avoid a check/write race
// among ingestion callers in this process; the history is the durable marker.
static RECORD_WRITE: Mutex<()> = Mutex::new(());

pub(crate) fn register_component(catalog: &mut ComponentCatalog) -> Result<()> {
    let fields: Ports = TEXT_FIELDS
        .into_iter()
        .map(|field| (field.into(), Type::Text))
        .chain([
            ("summary".into(), Type::Text),
            ("received".into(), Type::Time),
        ])
        .chain(LINK_KINDS.map(|kind| (kind.into(), Type::List(Box::new(Type::EntityRef)))))
        .collect();
    catalog.register(ComponentDescription {
        name: COMPONENT.into(),
        fields,
    })?;
    Ok(())
}

pub(super) fn link_matches_type(kind: &str, target: &SlotEntity) -> bool {
    let nominal = match kind {
        "sender" => &["Person", "ProfileMailbox"][..],
        "person" => &["Person"][..],
        "task" => &["Task"],
        "meeting" => &["Meeting"],
        "letter" => &[COMPONENT, "ReceivedMail"],
        _ => return false,
    };
    target
        .slots
        .values()
        .any(|entry| nominal.contains(&entry.slot.type_id.0.as_str()))
}

/// Record the actual inbound, not a model-provided copy of it. The source is
/// already stored by intake. The host clock timestamps the write event, while
/// `received` is the actual inbound time for as-of lookups. One Set commits both
/// the mail and all its links. Replay does not overwrite later curation.
/// Independent writer processes are not coordinated by the in-process lock.
pub(crate) fn record(
    host: &UserHost,
    event: &Bindings,
    summary: &str,
    links: &[(String, EntityId)],
) -> Result<()> {
    // Older saved plans can contain a mailbox misclassified as a person.
    // Recheck the links when applying them so the letter can still settle.
    let reader = host.memory.reader();
    let mut valid = Vec::with_capacity(links.len());
    for (kind, id) in links {
        if reader
            .slot_entity(id)?
            .is_some_and(|target| link_matches_type(kind, &target))
        {
            valid.push((kind.clone(), id.clone()));
        }
    }
    record_mail(&host.memory, event, summary, &valid)
}

fn record_mail(
    memory: &Arc<MemoryStore>,
    event: &Bindings,
    summary: &str,
    links: &[(String, EntityId)],
) -> Result<()> {
    let source = text_field(event, "source")?;
    let reader = memory.reader();
    if reader.source(source)?.is_none() {
        return Err("ingestion mail source is missing".into());
    }
    let _lock = RECORD_WRITE.lock().expect("ingested mail write lock");
    let entity = memory.reserve_entity(NAMESPACE, source)?;
    let name = SLOT.try_into()?;
    let mut after = 0;
    loop {
        let history = reader.slot_history(&entity, after, 64)?;
        if history.iter().any(|entry| {
            entry.source == source
                && matches!(&entry.kind, SlotEventKind::Set { entity: id, name: n, slot }
                    if id == &entity && n == &name && slot.type_id.0 == COMPONENT)
        }) {
            return Ok(());
        }
        if history.len() < 64 {
            break;
        }
        after = history.last().expect("nonempty page").id;
    }

    let mut fields = Bindings::new();
    for field in TEXT_FIELDS {
        let key = if field == "mail_id" { "id" } else { field };
        fields.insert(field.into(), Value::Text(text_field(event, key)?.into()));
    }
    fields.insert("received".into(), Value::Time(received(event)?.into()));
    fields.insert("summary".into(), Value::Text(summary.into()));
    let mut canonical = BTreeSet::new();
    for (kind, target) in links {
        let target = reader
            .slot_entity(target)?
            .ok_or("ingestion link target is missing")?;
        if target.id == entity || !link_matches_type(kind, &target) {
            return Err(
                "ingestion link target has the wrong entity type or is self-referential".into(),
            );
        }
        canonical.insert((kind.as_str(), target.id));
    }
    for kind in LINK_KINDS {
        let targets = canonical
            .iter()
            .filter(|(label, _)| *label == kind)
            .map(|(_, id)| Value::EntityRef(id.clone()))
            .collect();
        fields.insert(kind.into(), Value::List(targets));
    }
    memory.apply_trusted_slot(
        source,
        SlotChange::Set {
            entity,
            name,
            slot: Slot {
                type_id: COMPONENT.into(),
                value: Value::Record(fields),
            },
        },
    )?;
    Ok(())
}

/// Admit a manager-only Todo, not a delivery or signature. Caller must have
/// verified that successful tools observed the actual inbound source as evidence
/// for this intent. Existing Todo rules apply (including the hands-only cap,
/// which can record overflow rather than an admitted row). Reply To­dos and their
/// letter view currently require imported inbox sources.
pub(crate) fn todo(
    host: &UserHost,
    event: &Bindings,
    kind: &str,
    reason: &str,
    title: &str,
) -> Result<()> {
    let source = text_field(event, "source")?;
    // Match the imported inbox's local date convention. Do not use replay time.
    let zone = chrono_tz::Europe::Moscow;
    let date = DateTime::parse_from_rfc3339(received(event)?)?
        .with_timezone(&zone)
        .date_naive();
    let selection = match kind {
        "manager_reply" => Selection::Reply { person: None },
        "manager_signature" => Selection::HandsOnly {
            title: title.into(),
            entity: mail_entity_for_source(&host.memory.reader(), source)?.map(|id| id.0),
            monday: false,
        },
        _ => return Err("unknown manager-only ingestion Todo kind".into()),
    };
    host.admit_todos(
        vec![Candidate {
            source: source.into(),
            why: reason.into(),
            date,
            selection,
        }],
        zone,
    )
}

fn text_field<'a>(event: &'a Bindings, key: &str) -> Result<&'a str> {
    match event.get(key) {
        Some(Value::Text(text)) => Ok(text),
        _ => Err(format!("invalid inbound mail field {key}").into()),
    }
}

fn received(event: &Bindings) -> Result<&str> {
    match event.get("received") {
        Some(Value::Time(time)) => Ok(time),
        _ => Err("invalid inbound mail time".into()),
    }
}

/// Find the current entity for a recorded inbound without reserving a new ID.
pub(crate) fn mail_entity_for_source(
    reader: &MemoryReader,
    source: &str,
) -> Result<Option<EntityId>> {
    let ids = reader.find_slots_with_fields(
        &[],
        &[SlotFieldFilter {
            selector: SlotSelector {
                name: Some(SLOT.try_into()?),
                type_id: COMPONENT.into(),
            },
            fields: [("source".into(), Value::Text(source.into()))].into(),
        }],
        None,
        2,
    )?;
    match ids.as_slice() {
        [] => Ok(None),
        [id] => Ok(Some(id.clone())),
        _ => Err("ambiguous ingested mail source".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mail(source: &str) -> Bindings {
        [
            ("source".into(), Value::Text(source.into())),
            ("id".into(), Value::Text("same-provider-id".into())),
            ("subject".into(), Value::Text("Question".into())),
            ("from_email".into(), Value::Text("a@example.test".into())),
            (
                "received".into(),
                Value::Time("2030-12-07T12:00:00+03:00".into()),
            ),
        ]
        .into()
    }

    #[test]
    fn source_identifies_mail_and_links_survive_reopen_without_duplicate_history() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("memory.sqlite");
        let mut catalog = ComponentCatalog::starter();
        register_component(&mut catalog)?;
        let open = || MemoryStore::open(&path, catalog.clone(), BTreeSet::new()).map(Arc::new);
        let memory = open()?;
        memory.put_source("inbound-a", "original A")?;
        memory.put_source("inbound-b", "original B")?;
        let a = mail("inbound-a");
        let b = mail("inbound-b");
        record_mail(&memory, &a, "First letter", &[])?;
        let a_id = mail_entity_for_source(&memory.reader(), "inbound-a")?.unwrap();
        assert!(record_mail(&memory, &b, "Wrong kind", &[("task".into(), a_id.clone())]).is_err());
        assert!(mail_entity_for_source(&memory.reader(), "inbound-b")?.is_none());
        let links = [
            ("letter".into(), a_id.clone()),
            ("letter".into(), a_id.clone()),
        ];
        record_mail(&memory, &b, "Second letter", &links)?;
        let b_id = mail_entity_for_source(&memory.reader(), "inbound-b")?.unwrap();
        assert_ne!(a_id, b_id);
        drop(memory);
        let memory = open()?;
        record_mail(&memory, &b, "Must not replace accepted summary", &[])?;
        let reader = memory.reader();
        assert_eq!(
            mail_entity_for_source(&reader, "inbound-b")?,
            Some(b_id.clone())
        );
        let links = reader.slot_links(&b_id, 10)?;
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].field, "letter");
        assert_eq!(links[0].target, a_id);
        let history = reader.slot_history(&b_id, 0, 10)?;
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].source, "inbound-b");
        let entity = reader.slot_entity(&b_id)?.unwrap();
        let Value::Record(fields) = &entity.slots[SLOT].slot.value else {
            panic!("expected mail fields")
        };
        assert_eq!(fields["received"], b["received"]);
        assert_eq!(fields["summary"], Value::Text("Second letter".into()));
        Ok(())
    }
}
