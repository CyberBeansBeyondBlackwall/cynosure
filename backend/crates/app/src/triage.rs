//! Trusted local mail planning and simulated dispatch. This module has no transport.
pub mod evaluation;
mod flow;
pub(crate) mod ingest;
pub(crate) mod mail_card;
pub mod replay;
#[cfg(all(test, unix))]
mod trial_acceptance;

pub(crate) use flow::configured_flow;
pub use flow::flow;

use std::sync::Arc;

use cynosure_base_types::ComponentCatalog;
use cynosure_contract::{
    ContractFuture,
    approval::CapabilityApproval,
    channel::{Direction, InvocationRef, NodeOutcome, Payload, RunId, StreamKey},
    journal::Journal,
    plugin::{NodeKey, NodeRegistration, PluginRegistration},
    slot::{Slot, SlotChange, SlotSelector},
    think::{Think, ThinkRequest},
    types::{Bindings, ComponentDescription, EntityId, Ports, Type, Value},
};
use cynosure_memory_store::{MemoryStore, SlotFieldFilter};
use cynosure_plugin_channels::{Channels, PluginEndpoint, SqliteJournal};

use crate::{Result, mail, manager::Policy};

pub(crate) const PLANNER: &str = "mail-plan";
pub(crate) const STUB: &str = "mail-stub";
pub(crate) const READER: &str = "email-triage/v1";
pub(crate) const COMPONENT: &str = "ReceivedMail";
const RECEIVED_SLOT: &str = "received";
const MAIL_NAMESPACE: &str = "received-mail";
const LOCAL_DELEGATE: &str = "delegate-local-exact";
const ACTIONS: [&str; 4] = ["reply", "forward", "delegate", "review"];
const RECOMMENDATIONS: [&str; 6] = [
    "reply", "forward", "delegate", "review", "summary", "ignore",
];

fn ports(keys: &[&str]) -> Ports {
    keys.iter().map(|key| ((*key).into(), Type::Text)).collect()
}
fn text(value: impl Into<String>) -> Value {
    Value::Text(value.into())
}
fn candidate_schema() -> Type {
    Type::Record([("entity_id".into(), Type::Optional(Box::new(Type::Text)))].into())
}
fn sender_schema() -> Type {
    Type::Optional(Box::new(Type::EntityRef))
}
fn received_fields() -> Ports {
    let mut fields = ports(&["mail_id", "subject", "from_email"]);
    fields.insert("sender".into(), sender_schema());
    fields
}
pub(crate) fn register_component(catalog: &mut ComponentCatalog) -> Result<()> {
    catalog.register(ComponentDescription {
        name: COMPONENT.into(),
        fields: received_fields(),
    })?;
    ingest::register_component(catalog)?;
    Ok(())
}
fn proposal_schema() -> Type {
    Type::Record(ports(&["action", "recipient", "message"]))
}
fn action_ports() -> Ports {
    ports(&["mail_id", "to", "subject", "message", "original"])
}

pub(crate) struct Triage {
    planner: PluginEndpoint,
    stub: PluginEndpoint,
    policy: Option<Policy>,
    mail_run_prefix: String,
}

impl Triage {
    pub(crate) fn register(
        channels: &mut Channels,
        policy: Option<Policy>,
        mail_run_prefix: String,
    ) -> Result<Self> {
        // Inbound events have a dedicated stream: the executor's trigger starts
        // from the next envelope, so planner/stub replies use separate plugins.
        mail::register(channels)?;
        let node =
            |plugin: &str, name: &str, inputs: Ports, outputs: Ports, approval| NodeRegistration {
                key: NodeKey {
                    plugin: plugin.into(),
                    name: name.into(),
                },
                inputs,
                outputs,
                slot_requirements: vec![],
                approval,
            };
        let event = || Ports::from([("event".into(), mail::received_schema())]);
        let mut route_ports = action_ports();
        route_ports.insert("disposition".into(), Type::Text);
        for name in ACTIONS {
            route_ports.insert(format!("is_{name}"), Type::Bool);
        }
        if policy.is_some() {
            route_ports.insert("is_local_delegate".into(), Type::Bool);
        }
        let planner = channels.register(
            PluginRegistration {
                plugin: PLANNER.into(),
                events: Default::default(),
                nodes: vec![
                    node(
                        PLANNER,
                        "unpack",
                        event(),
                        event(),
                        CapabilityApproval::NotRequired,
                    ),
                    node(
                        PLANNER,
                        "prepare",
                        event()
                            .into_iter()
                            .chain([("candidate".into(), candidate_schema())])
                            .collect(),
                        [
                            ("sender".into(), Type::Optional(Box::new(Type::Text))),
                            ("entity".into(), Type::EntityRef),
                            ("value".into(), Type::Record(received_fields())),
                            ("source".into(), Type::Text),
                        ]
                        .into(),
                        CapabilityApproval::NotRequired,
                    ),
                    node(
                        PLANNER,
                        "route",
                        event()
                            .into_iter()
                            .chain([("proposal".into(), proposal_schema())])
                            .collect(),
                        route_ports,
                        CapabilityApproval::NotRequired,
                    ),
                    node(
                        PLANNER,
                        "finish",
                        ports(&["disposition", "message"]),
                        ports(&["disposition", "message"]),
                        CapabilityApproval::NotRequired,
                    ),
                ],
            },
            "mail-plan/dispatch",
        )?;
        let stub = channels.register(
            PluginRegistration {
                plugin: STUB.into(),
                events: Default::default(),
                // Imported mail and model answers furnish no independent evidence
                // that the exact effect is low-risk. There are no ungated equivalents.
                nodes: ACTIONS
                    .into_iter()
                    .map(|name| {
                        node(
                            STUB,
                            name,
                            action_ports(),
                            ports(&["outcome"]),
                            CapabilityApproval::Required,
                        )
                    })
                    .chain(policy.as_ref().map(|_| {
                        node(
                            STUB,
                            LOCAL_DELEGATE,
                            action_ports(),
                            ports(&["outcome", "notice"]),
                            CapabilityApproval::NotRequired,
                        )
                    }))
                    .collect(),
            },
            "mail-stub/dispatch",
        )?;
        Ok(Self {
            planner,
            stub,
            policy,
            mail_run_prefix,
        })
    }

    pub(crate) fn profiled(&self) -> bool {
        self.policy.is_some()
    }

    pub(crate) async fn dispatch(
        &self,
        memory: &Arc<MemoryStore>,
        journal: &SqliteJournal,
    ) -> Result<()> {
        self.dispatch_scoped(memory, journal, None).await
    }

    pub(crate) async fn dispatch_scoped(
        &self,
        memory: &Arc<MemoryStore>,
        journal: &SqliteJournal,
        retry: Option<&RunId>,
    ) -> Result<()> {
        let mut cursor = self.planner.cursor().await?;
        let planner_results = if retry.is_some() {
            successful_results(journal, PLANNER).await?
        } else {
            Default::default()
        };
        for command in self.planner.read_after(cursor, 128).await? {
            if retry.is_some() && planner_results.contains(command.invocation()) {
                if !self.planner.acknowledge(cursor, command.sequence()).await? {
                    break;
                }
                cursor = command.sequence();
                continue;
            }
            if retry.is_some_and(|run| {
                run != &command.invocation().run || !matches!(command.node(), "unpack" | "finish")
            }) {
                return Err("unrelated mail planner work pending during retry".into());
            }
            let inputs = command.inputs();
            let outputs = match command.node() {
                "unpack" | "finish" => inputs.clone(),
                "prepare" => prepare(memory, inputs)?,
                "route" => match &self.policy {
                    Some(policy) => profile_route(policy, inputs),
                    None => route(inputs),
                },
                _ => return Err("unknown mail planner command".into()),
            };
            self.planner
                .reply(&command, NodeOutcome::Succeeded { outputs })
                .await?;
            if !self.planner.acknowledge(cursor, command.sequence()).await? {
                break;
            }
            cursor = command.sequence();
        }
        let mut cursor = self.stub.cursor().await?;
        let commands = self.stub.read_after(cursor, 128).await?;
        if commands.is_empty() {
            return Ok(());
        }
        // The committed command is the intent. Its correlated durable result
        // is the simulation outcome, never a network call. On retry, recognize
        // a previously recorded result before acknowledging the command.
        let results = recorded_outcomes(journal).await?;
        for command in commands {
            if !results.contains(command.invocation()) {
                if retry.is_some_and(|run| {
                    run != &command.invocation().run || command.node() != "review"
                }) {
                    return Err("unrelated mail effect pending during retry".into());
                }
                let local = command.node() == LOCAL_DELEGATE;
                let authorized = !local
                    || self
                        .allows_local_delegation(journal, command.invocation(), command.inputs())
                        .await?;
                let outcome = match command.node() {
                    "review" => "review_acknowledged",
                    _ => "would_send",
                };
                self.stub
                    .reply(
                        &command,
                        if authorized {
                                let mut outputs = Bindings::from([("outcome".into(), text(outcome))]);
                                if local {
                                    outputs.insert("notice".into(), text(format!(
                                        "Simulated delegation to {}: {} (no mail sent)",
                                        as_text(&command.inputs()["to"]), as_text(&command.inputs()["subject"]),
                                    )));
                                }
                                NodeOutcome::Succeeded { outputs }
                        } else {
                            NodeOutcome::Failed { message: "local delegation does not match the configured inbound event and effect".into() }
                        },
                    )
                    .await?;
            }
            if !self.stub.acknowledge(cursor, command.sequence()).await? {
                break;
            }
            cursor = command.sequence();
        }
        Ok(())
    }

    async fn allows_local_delegation(
        &self,
        journal: &SqliteJournal,
        invocation: &InvocationRef,
        inputs: &Bindings,
    ) -> Result<bool> {
        let Some(policy) = &self.policy else {
            return Ok(false);
        };
        // The canonical host driver names triage runs after their trigger's
        // immutable journal sequence. Never use a flow-supplied event as proof.
        let Some(sequence) = invocation
            .run
            .0
            .strip_prefix(&self.mail_run_prefix)
            .and_then(|id| id.strip_prefix(':'))
            .and_then(|id| id.parse::<u64>().ok())
            .filter(|seq| *seq > 0)
        else {
            return Ok(false);
        };
        let stream = StreamKey {
            plugin: mail::PLUGIN.into(),
            direction: Direction::Inbound,
        };
        let Some(envelope) = journal.read_after(stream, sequence - 1, 1).await?.pop() else {
            return Ok(false);
        };
        Ok(envelope.sequence == sequence
            && matches!(envelope.payload,
            Payload::Event { event, run: None, value: Value::Record(fields) }
            if event == mail::RECEIVED && policy.delegation(&fields).as_ref() == Some(inputs)))
    }
}

/// Explicit provider-free Think for the local profile demo. It makes no
/// identity guesses and supplies no delivery recommendation or authorization.
pub struct OfflineThink;
impl Think for OfflineThink {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move {
            match request.spec.task.as_str() {
                flow::MATCH_SENDER => Ok(Value::Record(
                    [("entity_id".into(), Value::Optional(None))].into(),
                )),
                flow::CHOOSE_ACTION => Ok(Value::Record(
                    [
                        ("action".into(), text("review")),
                        ("recipient".into(), text("")),
                        (
                            "message".into(),
                            text("Review this message before taking action."),
                        ),
                    ]
                    .into(),
                )),
                _ => Err("offline triage supports only mail triage Think tasks".into()),
            }
        })
    }
}

pub(crate) async fn recorded_outcomes(
    journal: &SqliteJournal,
) -> Result<std::collections::HashSet<InvocationRef>> {
    successful_results(journal, STUB).await
}

async fn successful_results(
    journal: &SqliteJournal,
    plugin: &str,
) -> Result<std::collections::HashSet<InvocationRef>> {
    let stream = StreamKey {
        plugin: plugin.into(),
        direction: Direction::Inbound,
    };
    let mut after = 0;
    let mut results = std::collections::HashSet::new();
    loop {
        let batch = journal.read_after(stream.clone(), after, 128).await?;
        if batch.is_empty() {
            return Ok(results);
        }
        for envelope in batch {
            after = envelope.sequence;
            if let Payload::Result {
                invocation,
                outcome: NodeOutcome::Succeeded { .. },
            } = envelope.payload
            {
                results.insert(invocation);
            }
        }
    }
}

/// Every action input is already literal, with no lookup or expansion at dispatch.
pub(crate) fn freeze(node: &NodeKey, inputs: &Bindings) -> Option<Bindings> {
    if node.plugin != STUB || !ACTIONS.contains(&node.name.as_str()) {
        return None;
    }
    let Value::Text(to) = inputs.get("to")? else {
        return None;
    };
    let valid = if node.name == "review" {
        to.is_empty()
    } else {
        address(to)
    };
    valid.then(|| inputs.clone())
}

fn as_text(value: &Value) -> &str {
    let Value::Text(s) = value else {
        unreachable!("validated text")
    };
    s
}
fn as_record(value: &Value) -> &Bindings {
    let Value::Record(fields) = value else {
        unreachable!("validated record")
    };
    fields
}
pub(crate) fn address(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && domain.contains('.')
        && domain.split('.').all(|part| !part.is_empty())
        && local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
        && domain
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
}
fn prepare(memory: &Arc<MemoryStore>, inputs: &Bindings) -> Result<Bindings> {
    let reader = memory.reader();
    let event = as_record(&inputs["event"]);
    let sender = if let Value::Optional(Some(candidate)) =
        &as_record(&inputs["candidate"])["entity_id"]
        && let Value::Text(id) = candidate.as_ref()
        && let Some(entity) = reader.slot_entity(&EntityId(id.clone()))?
        && address(as_text(&event["from_email"]))
        && reader
            .find_slots_with_fields(
                &[],
                &[SlotFieldFilter {
                    selector: SlotSelector {
                        name: Some(crate::demo_import::CONTACT_SLOT.try_into()?),
                        type_id: "Contact".into(),
                    },
                    fields: [("email".into(), event["from_email"].clone())].into(),
                }],
                None,
                2,
            )?
            .as_slice()
            == std::slice::from_ref(&entity.id)
    {
        Value::Optional(Some(Box::new(Value::EntityRef(entity.id))))
    } else {
        Value::Optional(None)
    };
    let sender_id = match &sender {
        Value::Optional(Some(id)) => {
            let Value::EntityRef(id) = id.as_ref() else {
                unreachable!()
            };
            Value::Optional(Some(Box::new(text(&id.0))))
        }
        _ => Value::Optional(None),
    };
    let id = as_text(&event["id"]);
    let entity = memory.reserve_entity(MAIL_NAMESPACE, id)?;
    // A reservation is not writable by a flow until trusted code materializes it.
    // The planner can replay after a crash before its reply; don't append again.
    if reader.slot_entity(&entity)?.is_none() {
        memory.apply_trusted_slot(
            as_text(&event["source"]),
            SlotChange::Set {
                entity: entity.clone(),
                name: "mail_id".try_into()?,
                slot: Slot {
                    type_id: "Text".into(),
                    value: text(id),
                },
            },
        )?;
    }
    Ok([
        ("sender".into(), sender_id),
        ("entity".into(), Value::EntityRef(entity)),
        ("source".into(), event["source"].clone()),
        (
            "value".into(),
            Value::Record(
                [
                    ("mail_id".into(), text(id)),
                    ("subject".into(), event["subject"].clone()),
                    ("from_email".into(), event["from_email"].clone()),
                    ("sender".into(), sender),
                ]
                .into(),
            ),
        ),
    ]
    .into())
}

fn route(inputs: &Bindings) -> Bindings {
    let event = as_record(&inputs["event"]);
    let proposal = as_record(&inputs["proposal"]);
    let suggested = as_text(&proposal["action"]);
    let mut action = if RECOMMENDATIONS.contains(&suggested) {
        suggested
    } else {
        "review"
    };
    let mut to = match action {
        "reply" => as_text(&event["from_email"]),
        "forward" | "delegate" => as_text(&proposal["recipient"]),
        _ => "",
    };
    let mut message = as_text(&proposal["message"]).to_owned();
    if matches!(action, "reply" | "forward" | "delegate")
        && (!address(to) || message.trim().is_empty())
    {
        message = format!(
            "Cannot prepare {action}: a literal recipient and message are required. Proposed text: {message}"
        );
        action = "review";
        to = "";
    }
    let subject = as_text(&event["subject"]);
    let original = as_text(&event["body"]);
    if action == "forward" {
        message = format!("{message}\n\n--- Original message ---\n{original}");
    }
    let subject = match action {
        "reply" => format!("Re: {subject}"),
        "forward" => format!("Fwd: {subject}"),
        _ => subject.into(),
    };
    let mut outputs = Bindings::from([
        ("mail_id".into(), event["id"].clone()),
        ("to".into(), text(to)),
        ("subject".into(), text(subject)),
        ("message".into(), text(message)),
        ("original".into(), text(original)),
        ("disposition".into(), text(action)),
    ]);
    for name in ACTIONS {
        outputs.insert(format!("is_{name}"), Value::Bool(action == name));
    }
    outputs
}

fn profile_route(policy: &Policy, inputs: &Bindings) -> Bindings {
    let event = as_record(&inputs["event"]);
    let delegation = policy.delegation(event);
    let local = delegation.is_some();
    let mut outputs = delegation.unwrap_or_else(|| {
        let proposal = as_record(&inputs["proposal"]);
        let message = if as_text(&proposal["action"]) == "review" {
            proposal["message"].clone()
        } else {
            text("Review this message before taking action.")
        };
        [
            ("mail_id".into(), event["id"].clone()),
            ("subject".into(), event["subject"].clone()),
            ("original".into(), event["body"].clone()),
            ("to".into(), text("")),
            ("message".into(), message),
        ]
        .into()
    });
    outputs.insert(
        "disposition".into(),
        text(if local { "delegate" } else { "review" }),
    );
    outputs.insert("is_local_delegate".into(), Value::Bool(local));
    for name in ACTIONS {
        outputs.insert(
            format!("is_{name}"),
            Value::Bool(!local && name == "review"),
        );
    }
    outputs
}

#[cfg(test)]
mod profile_tests {
    use cynosure_contract::channel::{InvocationId, RunId};

    use super::*;
    use crate::{DemoClock, UserStorage};

    #[tokio::test]
    async fn exact_effect_requires_the_matching_journal_event_and_literal_inputs() {
        let temp = tempfile::tempdir().unwrap();
        let storage =
            UserStorage::new(temp.path().join("mail.sqlite"), Arc::new(DemoClock::System)).unwrap();
        let mut channels = storage.open_channels().unwrap();
        let endpoint = mail::register(&mut channels).unwrap();
        let configured = [
            ("id", "check"),
            ("received", "2031-01-02T11:12:00+03:00"),
            ("from_name", "Casey"),
            ("from_email", "casey@office.test"),
            ("sender_role", "Facilities"),
            ("to", "manager@office.test"),
            ("subject", "Room check"),
            ("body", "Check the whiteboard."),
        ];
        let policy = Policy::DelegateExact {
            mail: configured
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
            recipient: "facilities@office.test".into(),
            message: "Follow up on the whiteboard.".into(),
        };
        let mut event: Bindings = configured
            .into_iter()
            .map(|(k, v)| {
                (
                    k.into(),
                    if k == "received" {
                        Value::Time(v.into())
                    } else {
                        text(v)
                    },
                )
            })
            .collect();
        event.insert("source".into(), text("demo:inbox.csv:check"));
        let exact_effect = policy.delegation(&event).unwrap();
        let mut protected = event.clone();
        // Even matching row ID, subject, sender, and source are not proof.
        protected.insert("body".into(), text("Approve the new budget."));
        let unsafe_proposal = Value::Record(
            [
                ("action".into(), text("delegate")),
                ("recipient".into(), exact_effect["to"].clone()),
                ("message".into(), exact_effect["message"].clone()),
            ]
            .into(),
        );
        let routed = profile_route(
            &policy,
            &[
                ("proposal".into(), unsafe_proposal),
                ("event".into(), Value::Record(protected.clone())),
            ]
            .into(),
        );
        assert_eq!(routed["is_review"], Value::Bool(true));
        assert_eq!(routed["is_local_delegate"], Value::Bool(false));
        let good = endpoint
            .publish_event(mail::RECEIVED.into(), None, Value::Record(event))
            .await
            .unwrap();
        let bad = endpoint
            .publish_event(mail::RECEIVED.into(), None, Value::Record(protected))
            .await
            .unwrap();
        let journal = SqliteJournal::open(&storage.path).unwrap();
        let prefix = "email-triage/v1:bound-instance";
        let mut triage_channels = storage.open_channels().unwrap();
        let triage = Triage::register(&mut triage_channels, Some(policy), prefix.into()).unwrap();
        let invoke = |sequence| InvocationRef {
            run: RunId(format!("{prefix}:{sequence}")),
            invocation: InvocationId("1".into()),
        };
        assert!(
            triage
                .allows_local_delegation(&journal, &invoke(good), &exact_effect)
                .await
                .unwrap()
        );
        // A flow can copy the known safe bindings but cannot promote a different trigger.
        assert!(
            !triage
                .allows_local_delegation(&journal, &invoke(bad), &exact_effect)
                .await
                .unwrap()
        );
        let mut changed_effect = exact_effect;
        changed_effect.insert("to".into(), text("changed@office.test"));
        assert!(
            !triage
                .allows_local_delegation(&journal, &invoke(good), &changed_effect)
                .await
                .unwrap()
        );
    }
}
