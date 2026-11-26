//! Opt-in, post-meeting protocol flow. The mail capability has no transport.
mod archive;
mod flow;
mod grounding;
mod model;
mod tasks;

pub use archive::{Transcript, load_archive};
pub use model::{Item, Protocol, Task};
pub(crate) use tasks::register_component;

use std::{
    collections::{BTreeMap, HashSet},
    fmt::Write,
    sync::Arc,
    time::Instant,
};

use cynosure_contract::{
    approval::CapabilityApproval::{NotRequired, Required},
    channel::{Direction, NodeOutcome, Payload, RunId, StreamKey},
    journal::{CursorKey, Journal},
    plugin::{NodeKey, NodeRegistration, PluginRegistration},
    think::Think,
    types::{Bindings, Ports, Type, Value},
};
use cynosure_flow_executor::Start;
use cynosure_plugin_channels::{Channels, PluginEndpoint, ReceivedCommand};

use crate::{Result, UserHost, UserStorage, api::MessageDraft, web_ask};
use model::{as_list, as_record, as_text, text};

const PLUGIN: &str = "meeting_protocol";
const TRIGGER: &str = "meeting";
const ENDED: &str = "ended";
const READER: &str = "meeting-protocol/trigger";
// Neither transcript nor model may choose a destination.
pub(crate) const DESTINATION: &str = "participants@example.invalid";

fn key(name: &str) -> NodeKey {
    NodeKey {
        plugin: PLUGIN.into(),
        name: name.into(),
    }
}
pub(crate) fn mail_node() -> NodeKey {
    key("simulate_mail")
}

pub(crate) fn freeze(node: &NodeKey, inputs: &Bindings) -> Option<Bindings> {
    if *node != mail_node() || inputs.len() != 1 {
        return None;
    }
    let message = as_text(inputs.get("message")?).ok()?;
    (!message.trim().is_empty()).then(|| inputs.clone())
}

pub(crate) struct Installed {
    commands: PluginEndpoint,
    events: PluginEndpoint,
}

impl Installed {
    fn register(channels: &mut Channels) -> Result<Self> {
        let ports = |pairs: &[(&str, Type)]| -> Ports {
            pairs
                .iter()
                .map(|(k, v)| ((*k).into(), v.clone()))
                .collect()
        };
        let nodes = [
            (
                "prepare",
                ports(&[("event", model::event_type())]),
                ports(&[("event", model::event_type()), ("transcript", Type::Text)]),
            ),
            (
                "render",
                ports(&[
                    ("event", model::event_type()),
                    ("protocol", model::grounded_type()),
                ]),
                ports(&[
                    ("draft", web_ask::draft_type()),
                    ("protocol", model::output_type()),
                    ("message", Type::Text),
                ]),
            ),
            (
                "review",
                ports(&[("decision", web_ask::decision_type())]),
                ports(&[
                    ("comment", Type::Text),
                    ("commented", Type::Bool),
                    ("accepted", Type::Bool),
                ]),
            ),
            (
                "simulate_mail",
                ports(&[("message", Type::Text)]),
                ports(&[("outcome", Type::Text)]),
            ),
            (
                "record_tasks",
                ports(&[
                    ("event", model::event_type()),
                    ("protocol", model::output_type()),
                ]),
                ports(&[("outcome", Type::Text)]),
            ),
            ("rejected", Ports::new(), ports(&[("outcome", Type::Text)])),
        ]
        .into_iter()
        .map(|(name, inputs, outputs)| NodeRegistration {
            key: key(name),
            inputs,
            outputs,
            slot_requirements: vec![],
            approval: if name == "simulate_mail" {
                Required
            } else {
                NotRequired
            },
        })
        .collect();
        let commands = channels.register(
            PluginRegistration {
                plugin: PLUGIN.into(),
                nodes,
                events: Default::default(),
            },
            "meeting-protocol/dispatch",
        )?;
        let events = channels.register(
            PluginRegistration {
                plugin: TRIGGER.into(),
                nodes: vec![],
                events: [(ENDED.into(), model::event_type())].into(),
            },
            "meeting/dispatch",
        )?;
        Ok(Self { commands, events })
    }

    pub(crate) async fn start_next(&self, host: &UserHost) -> Result<()> {
        let stream = StreamKey {
            plugin: TRIGGER.into(),
            direction: Direction::Inbound,
        };
        let cursor = host
            .journal
            .cursor(CursorKey {
                reader: READER.into(),
                stream: stream.clone(),
            })
            .await?;
        for row in host.journal.read_after(stream, cursor, 1).await? {
            let run = run_id(row.sequence);
            host.start(
                run,
                flow::flow(),
                Start::PluginEvent {
                    reader: READER.into(),
                },
            )
            .await?;
        }
        Ok(())
    }

    pub(crate) async fn dispatch(&self, host: &UserHost) -> Result<()> {
        let mut cursor = self.commands.cursor().await?;
        let commands = self.commands.read_after(cursor, 128).await?;
        if commands.is_empty() {
            return Ok(());
        }
        let stream = StreamKey {
            plugin: PLUGIN.into(),
            direction: Direction::Inbound,
        };
        let mut after = 0;
        let mut completed = HashSet::new();
        loop {
            let batch = host.journal.read_after(stream.clone(), after, 128).await?;
            let len = batch.len();
            for row in batch {
                after = row.sequence;
                if let Payload::Result { invocation, .. } = row.payload {
                    completed.insert(invocation);
                }
            }
            if len < 128 {
                break;
            }
        }
        for command in commands {
            if !completed.contains(command.invocation()) {
                let outcome = match dispatch_command(host, &command).await {
                    Ok(outputs) => NodeOutcome::Succeeded { outputs },
                    Err(_) => NodeOutcome::Failed {
                        message: format!("meeting protocol step failed: {}", command.node()),
                    },
                };
                self.commands.reply(&command, outcome).await?;
            }
            if !self
                .commands
                .acknowledge(cursor, command.sequence())
                .await?
            {
                break;
            }
            cursor = command.sequence();
        }
        Ok(())
    }
}

/// Dedicated composition. No scheduling, mail adapter or network tools.
pub fn open(storage: &UserStorage, think: Arc<dyn Think>) -> Result<Arc<UserHost>> {
    UserHost::open_meeting_protocol(
        storage,
        Arc::new(grounding::GroundedThink(think)),
        Installed::register,
    )
}

fn run_id(sequence: u64) -> RunId {
    RunId(format!("{READER}:{sequence}"))
}

/// Stage independent segment sources, then publish a durable trigger. Returns
/// the run ID and monotonic start time (import time is not part of draft latency).
pub async fn meeting_ended(host: &UserHost, transcript: &Transcript) -> Result<(RunId, Instant)> {
    let installed = host
        .meeting_protocol
        .as_ref()
        .ok_or("meeting protocol not installed")?;
    let event = transcript.stage(&host.memory)?;
    let published = Instant::now();
    let sequence = installed
        .events
        .publish_event(ENDED.into(), None, event)
        .await?;
    Ok((run_id(sequence), published))
}

async fn dispatch_command(host: &UserHost, command: &ReceivedCommand) -> Result<Bindings> {
    let input = command.inputs();
    Ok(match command.node() {
        "prepare" => {
            let mut transcript = String::new();
            for row in as_list(&as_record(&input["event"])?["segments"])? {
                let fields = as_record(row)?;
                writeln!(
                    transcript,
                    "[S{}] {}",
                    as_text(&fields["ref"])?,
                    as_text(&fields["text"])?
                )?;
            }
            [
                ("event".into(), input["event"].clone()),
                ("transcript".into(), text(transcript)),
            ]
            .into()
        }
        "render" => {
            let Value::Optional(Some(grounded)) = &input["protocol"] else {
                return Err("no grounded meeting draft".into());
            };
            let protocol = model::decode(grounded)?;
            let sources = evidence(&input["event"])?;
            protocol.validate(&sources)?;
            let message = render(&protocol, &sources)?;
            let draft = web_ask::draft_value(MessageDraft {
                recipient: "Руководитель · черновик протокола".into(),
                text: message.clone(),
            });
            [
                ("draft".into(), draft),
                ("protocol".into(), grounded.as_ref().clone()),
                ("message".into(), text(message)),
            ]
            .into()
        }
        "review" => {
            let Value::Sum { variant, payload } = &input["decision"] else {
                return Err("invalid review".into());
            };
            let comment = if let Some(value) = payload {
                as_text(value)?
            } else {
                ""
            };
            [
                ("comment".into(), text(comment)),
                ("commented".into(), Value::Bool(variant == "comment")),
                ("accepted".into(), Value::Bool(variant == "approve")),
            ]
            .into()
        }
        "simulate_mail" => {
            freeze(&mail_node(), input).ok_or("invalid mail command")?;
            // A reply in the local journal is the entire effect. No transport.
            outcome("would_send")
        }
        "record_tasks" => {
            let protocol = model::decode(&input["protocol"])?;
            let sources = evidence(&input["event"])?;
            protocol.validate(&sources)?;
            tasks::record_tasks(
                &host.memory,
                command.invocation(),
                &protocol.tasks,
                &sources,
            )
            .await?;
            outcome("tasks_recorded")
        }
        "rejected" => outcome("rejected"),
        _ => return Err("unknown meeting protocol command".into()),
    })
}

fn outcome(s: &str) -> Bindings {
    [("outcome".into(), text(s))].into()
}
struct SegmentEvidence<'a> {
    source: &'a str,
    time: &'a str,
    text: &'a str,
}

type Evidence<'a> = BTreeMap<String, SegmentEvidence<'a>>;

fn evidence(event: &Value) -> Result<Evidence<'_>> {
    as_list(&as_record(event)?["segments"])?
        .iter()
        .map(|row| {
            let row = as_record(row)?;
            Ok((
                as_text(&row["ref"])?.into(),
                SegmentEvidence {
                    source: as_text(&row["source"])?,
                    time: as_text(&row["time"])?,
                    text: as_text(&row["text"])?,
                },
            ))
        })
        .collect()
}

fn render(protocol: &Protocol, sources: &Evidence<'_>) -> Result<String> {
    let mut result = String::from("Протокол встречи\n");
    let cite = |refs: &[String]| {
        refs.iter()
            .map(|r| format!("{} ({})", sources[r].source, sources[r].time))
            .collect::<Vec<_>>()
            .join("; ")
    };
    for (heading, items) in [
        ("Решения", &protocol.decisions),
        ("Открытые вопросы", &protocol.questions),
    ] {
        writeln!(result, "\n{heading}:")?;
        if items.is_empty() {
            writeln!(result, "—")?;
        }
        for item in items {
            writeln!(result, "• {} [{}]", item.statement, cite(&item.refs))?;
        }
    }
    writeln!(result, "\nПоручения:")?;
    if protocol.tasks.is_empty() {
        writeln!(result, "—")?;
    }
    for task in &protocol.tasks {
        let due = match (&task.date, &task.timing, &task.condition) {
            (None, Some(timing), Some(condition)) => {
                format!("{timing}; условие: {condition} (календарная дата не определена)")
            }
            (None, None, Some(condition)) => {
                format!("условие: {condition} (интервал и календарная дата не определены)")
            }
            (Some(date), None, None) => date.clone(),
            (None, Some(timing), None) => format!("{timing} (календарная дата не определена)"),
            (None, None, None) => "не определён".into(),
            (Some(_), _, _) => return Err("invalid owner or deadline fields".into()),
        };
        writeln!(
            result,
            "• {} — ответственный: {}; срок: {} [{}]",
            task.statement,
            task.owner.as_deref().unwrap_or("не определён"),
            due,
            cite(&task.refs)
        )?;
    }
    Ok(result)
}

/// Inspect the exact validated protocol currently shown in web.ask. Review and
/// transport authorization still use the existing independent web handlers.
pub async fn pending_protocol(host: &UserHost, run: &RunId) -> Result<Option<Protocol>> {
    use cynosure_flow_executor::Status;
    if !matches!(host.status(run).await?, Status::AwaitingReply { request } if request.node == web_ask::registration().key)
    {
        return Ok(None);
    }
    let stream = StreamKey {
        plugin: PLUGIN.into(),
        direction: Direction::Inbound,
    };
    let mut after = 0;
    let mut last = None;
    loop {
        let batch = host.journal.read_after(stream.clone(), after, 128).await?;
        let len = batch.len();
        for row in batch {
            after = row.sequence;
            if let Payload::Result {
                invocation,
                outcome: NodeOutcome::Succeeded { outputs },
            } = row.payload
                && invocation.run == *run
                && let Some(value) = outputs.get("protocol")
            {
                last = Some(model::decode(value)?);
            }
        }
        if len < 128 {
            return Ok(last);
        }
    }
}

#[cfg(test)]
mod tests;
