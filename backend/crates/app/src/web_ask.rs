//! The only interactive widget contract: an ordinary plugin result, not an approval gate.
use cynosure_contract::{
    approval::CapabilityApproval,
    channel::{Direction, InvocationRef, NodeOutcome, Payload, StreamKey},
    journal::Journal,
    plugin::{NodeKey, NodeRegistration},
    types::{Bindings, Type, Value},
};
use cynosure_flow_executor::{Error as FlowError, Status};
use cynosure_plugin_channels::ReceivedCommand;
use std::{collections::HashSet, sync::Arc};
use tokio::sync::Mutex;

use crate::{Result, UserHost, api, calendar_reschedule};

const ASK: &str = "ask";
const PAGE: usize = 128;

// One serving process per database, as with UserHost::drive. The lock also
// covers the short interval after reply publication but before executor poll.
static DECISIONS: Mutex<()> = Mutex::const_new(());

pub fn registration() -> NodeRegistration {
    NodeRegistration {
        key: NodeKey {
            plugin: "web".into(),
            name: ASK.into(),
        },
        inputs: [("draft".into(), draft_type())].into(),
        outputs: [("decision".into(), decision_type())].into(),
        slot_requirements: vec![],
        approval: CapabilityApproval::NotRequired,
    }
}

pub fn draft_type() -> Type {
    Type::Record(
        [
            ("recipient".into(), Type::Text),
            ("text".into(), Type::Text),
        ]
        .into(),
    )
}

pub fn decision_type() -> Type {
    Type::Sum(
        [
            ("approve".into(), None),
            ("reject".into(), None),
            ("comment".into(), Some(Type::Text)),
        ]
        .into(),
    )
}

pub fn draft_value(draft: api::MessageDraft) -> Value {
    Value::Record(
        [
            ("recipient".into(), Value::Text(draft.recipient)),
            ("text".into(), Value::Text(draft.text)),
        ]
        .into(),
    )
}

pub(crate) fn draft(bindings: &Bindings) -> Result<api::MessageDraft> {
    if let Some(Value::Record(fields)) = bindings.get("draft")
        && let (Some(Value::Text(recipient)), Some(Value::Text(text))) =
            (fields.get("recipient"), fields.get("text"))
    {
        return Ok(api::MessageDraft {
            recipient: recipient.clone(),
            text: text.clone(),
        });
    }
    Err("invalid web.ask draft".into())
}

async fn answered(host: &UserHost) -> Result<HashSet<InvocationRef>> {
    let stream = StreamKey {
        plugin: "web".into(),
        direction: Direction::Inbound,
    };
    let mut cursor = 0;
    let mut answered = HashSet::new();
    loop {
        let rows = host
            .journal
            .read_after(stream.clone(), cursor, PAGE)
            .await?;
        let len = rows.len();
        for row in rows {
            cursor = row.sequence;
            if let Payload::Result { invocation, .. } = row.payload {
                answered.insert(invocation);
            }
        }
        if len < PAGE {
            return Ok(answered);
        }
    }
}

async fn waiting(host: &UserHost, command: &ReceivedCommand) -> Result<bool> {
    let key = match command.node() {
        ASK => registration().key,
        crate::assignment_followup::REMINDER_ASK => {
            crate::assignment_followup::reminder_ask_registration().key
        }
        calendar_reschedule::ASK_NODE => calendar_reschedule::ask_registration().key,
        _ => return Ok(false),
    };
    Ok(
        match host.executor.status(&command.invocation().run).await {
            Ok(Status::AwaitingReply { request }) => {
                request.invocation == *command.invocation() && request.node == key
            }
            Ok(_) | Err(FlowError::MissingRun | FlowError::CatalogChanged) => false,
            Err(err) => return Err(err.into()),
        },
    )
}

pub(crate) async fn pending(host: &UserHost) -> Result<Vec<api::Ask>> {
    Ok(pending_with_invocation(host)
        .await?
        .into_iter()
        .map(|(ask, _)| ask)
        .collect())
}

pub(crate) async fn pending_with_invocation(
    host: &UserHost,
) -> Result<Vec<(api::Ask, InvocationRef)>> {
    let mut cursor = 0;
    let mut cards = Vec::new();
    let answered = answered(host).await?;
    loop {
        let commands = host.web.read_after(cursor, PAGE).await?;
        let len = commands.len();
        for command in commands {
            cursor = command.sequence();
            if !answered.contains(command.invocation()) && waiting(host, &command).await? {
                cards.push((
                    api::Ask {
                        token: cursor.to_string(),
                        draft: draft(command.inputs())?,
                        calendar: (command.node() == calendar_reschedule::ASK_NODE)
                            .then(|| calendar_reschedule::preview(command.inputs()))
                            .transpose()?,
                    },
                    command.invocation().clone(),
                ));
            }
        }
        if len < PAGE {
            return Ok(cards);
        }
    }
}

pub(crate) async fn decide(
    host: Arc<UserHost>,
    sequence: u64,
    decision: api::AskDecision,
) -> Result<bool> {
    let (variant, payload) = match decision {
        api::AskDecision::Approve => ("approve", None),
        api::AskDecision::Reject => ("reject", None),
        api::AskDecision::Comment { text } => ("comment", Some(Box::new(Value::Text(text)))),
    };
    // A disconnected HTTP client must not release the lock while its SQLite
    // append may still be committing on the journal worker.
    tokio::spawn(async move {
        let _guard = DECISIONS.lock().await;
        let Some(command) = host
            .web
            .read_after(sequence - 1, 1)
            .await?
            .pop()
            .filter(|c| c.sequence() == sequence)
        else {
            return Ok(false);
        };
        if !waiting(&host, &command).await? || answered(&host).await?.contains(command.invocation())
        {
            return Ok(false);
        }
        host.web
            .reply(
                &command,
                NodeOutcome::Succeeded {
                    outputs: [(
                        "decision".into(),
                        Value::Sum {
                            variant: variant.into(),
                            payload,
                        },
                    )]
                    .into(),
                },
            )
            .await?;
        Ok(true)
    })
    .await?
}
