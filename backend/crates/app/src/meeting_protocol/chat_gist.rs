use std::fmt::Write;

use cynosure_contract::{
    approval::CapabilityApproval::NotRequired,
    chat::{ChatBody, ChatEntityId, TextPart},
    plugin::NodeRegistration,
    slot::{Slot, SlotChange, SlotName},
    types::{Bindings, EntityId, Ports, Type, Value},
};
use cynosure_plugin_channels::ReceivedCommand;

use super::{
    evidence, key,
    model::{as_list, as_record, as_text, event_type, record, text},
};
use crate::{
    Result, UserHost,
    web::entity_profile::{MEETING, MEETING_TRANSCRIPT},
};

pub(super) const NO_SPEECH: &str = "Встреча закончилась, в записи не было речи.";

fn notify_silence(host: &UserHost, key: &str) -> Result<()> {
    host.chat.publish(
        key,
        host.clock.now_ms(),
        ChatBody::Assistant {
            text: vec![TextPart::Text {
                text: NO_SPEECH.into(),
            }],
        },
        None,
        &[],
    )?;
    Ok(())
}

pub(super) fn registrations() -> [NodeRegistration; 3] {
    let node = |name, inputs, outputs| NodeRegistration {
        key: key(name),
        inputs,
        outputs,
        approval: NotRequired,
        slot_requirements: vec![],
    };
    let ports = |pairs: &[(&str, Type)]| {
        pairs
            .iter()
            .map(|(name, ty)| ((*name).into(), ty.clone()))
            .collect::<Ports>()
    };
    [
        node(
            "notify_silence",
            ports(&[("event", event_type())]),
            Ports::new(),
        ),
        node(
            "store_transcript",
            ports(&[("event", event_type())]),
            ports(&[
                ("transcript", Type::Text),
                ("title", Type::Text),
                ("entity", Type::EntityRef),
            ]),
        ),
        node(
            "notify_gist",
            ports(&[
                ("gist", Type::Text),
                ("title", Type::Text),
                ("entity", Type::EntityRef),
            ]),
            Ports::new(),
        ),
    ]
}

pub(super) fn dispatch(host: &UserHost, command: &ReceivedCommand) -> Result<Bindings> {
    let inputs = command.inputs();
    match command.node() {
        "store_transcript" => store_transcript(host, &inputs["event"], &command.invocation().run),
        "notify_silence" => {
            if !evidence(&inputs["event"])?.is_empty() {
                return Err("meeting has transcript segments".into());
            }
            notify_silence(
                host,
                &format!("meeting-gist/{}", command.invocation().run.0),
            )?;
            Ok(Bindings::new())
        }
        "notify_gist" => {
            let Value::EntityRef(entity) = &inputs["entity"] else {
                return Err("expected a meeting entity".into());
            };
            let gist = as_text(&inputs["gist"])?.trim();
            let key = format!(
                "meeting-gist/{}",
                serde_json::to_string(command.invocation())?
            );
            if gist == NO_SPEECH {
                notify_silence(host, &key)?;
                return Ok(Bindings::new());
            }
            if gist.is_empty() {
                return Err("empty meeting gist".into());
            }
            let gist: String = gist.chars().take(1200).collect();
            let parts = vec![
                TextPart::Text {
                    text: "Встреча «".into(),
                },
                TextPart::Entity {
                    id: ChatEntityId(entity.0.parse()?),
                    label: as_text(&inputs["title"])?.into(),
                },
                TextPart::Text {
                    text: format!("» закончилась. Суть: {gist}"),
                },
            ];
            host.chat.publish(
                &key,
                host.clock.now_ms(),
                ChatBody::Assistant { text: parts },
                None,
                &[],
            )?;
            Ok(Bindings::new())
        }
        _ => Err("unknown meeting gist step".into()),
    }
}

fn store_transcript(
    host: &UserHost,
    event: &Value,
    run: &cynosure_contract::channel::RunId,
) -> Result<Bindings> {
    let evidence = evidence(event)?;
    let packages = &host
        .meeting_protocol
        .as_ref()
        .ok_or("meeting protocol not installed")?
        .packages;
    let (source, meeting) = if let Some(first) = evidence.get("1") {
        (
            first.source.to_owned(),
            packages
                .metadata(&evidence)?
                .ok_or("meeting transcript has no package metadata")?,
        )
    } else {
        packages.silent_meeting(run)?
    };
    let mut transcript = String::new();
    let mut segments = Vec::new();
    // The event list preserves recording order, including two segments with
    // the same rounded offset.
    for segment in as_list(&as_record(event)?["segments"])? {
        let fields = as_record(segment)?;
        let offset = as_text(&fields["time"])?;
        let content = as_text(&fields["text"])?;
        writeln!(
            transcript,
            "[{offset}] {}",
            content.split_whitespace().collect::<Vec<_>>().join(" ")
        )?;
        segments.push(record([
            ("offset", text(offset)),
            ("text", text(content)),
            ("source", fields["source"].clone()),
        ]));
    }
    let entity = host.memory.reserve_entity("meeting-transcript", &source)?;
    set_slot(
        host,
        &entity,
        &source,
        "transcript",
        MEETING_TRANSCRIPT,
        record([("segments", Value::List(segments))]),
    )?;
    // The profile becomes visible once its complete transcript has been set.
    set_slot(
        host,
        &entity,
        &source,
        "profile_meeting",
        MEETING,
        record([
            ("title", text(&meeting.title)),
            ("start", Value::Time(meeting.start.to_rfc3339())),
            ("end", Value::Time(meeting.end.to_rfc3339())),
            ("about", text("")),
        ]),
    )?;
    Ok([
        ("entity".into(), Value::EntityRef(entity)),
        ("title".into(), text(meeting.title)),
        ("transcript".into(), text(transcript)),
    ]
    .into())
}

fn set_slot(
    host: &UserHost,
    entity: &EntityId,
    source: &str,
    name: &str,
    type_id: &str,
    value: Value,
) -> Result<()> {
    let name = SlotName::try_from(name)?;
    let slot = Slot {
        type_id: type_id.into(),
        value,
    };
    if let Some(entity) = host.memory.reader().slot_entity(entity)?
        && let Some(entry) = entity.slots.get(&name)
        && entry.source == source
        && entry.slot == slot
    {
        return Ok(());
    }
    host.memory.apply_trusted_slot(
        source,
        SlotChange::Set {
            entity: entity.clone(),
            name,
            slot,
        },
    )?;
    Ok(())
}
