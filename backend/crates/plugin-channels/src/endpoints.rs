use std::{
    collections::{BTreeMap, HashSet},
    error::Error,
    sync::Arc,
};

use cynosure_contract::{
    channel::{Direction, Envelope, InvocationRef, NodeOutcome, Payload, RunId, StreamKey},
    journal::{CommitOutcome, CursorAdvance, CursorKey, Journal, Transition},
    plugin::{EventName, NodeRegistration, PluginRegistration},
    types::{Bindings, Ports, Type, Value},
};

use crate::sqlite;

/// Semantic validation supplied by the host using the base-types implementation.
/// Binding validation must reject missing, extra, and incompatible ports.
pub trait Validator: Send + Sync {
    fn validate_value(&self, schema: &Type, value: &Value) -> Result<(), String>;
    fn validate_bindings(&self, ports: &Ports, bindings: &Bindings) -> Result<(), String>;
}

#[derive(Debug, thiserror::Error)]
pub enum ChannelError {
    #[error("invalid registration: {0}")]
    Registration(&'static str),
    #[error("unregistered plugin: {0}")]
    UnknownPlugin(String),
    #[error("unregistered node: {0}")]
    UnknownNode(String),
    #[error("unregistered event: {0}")]
    UnknownEvent(EventName),
    #[error("message does not match the registered schema: {0}")]
    InvalidValue(String),
    #[error("unexpected envelope on plugin stream")]
    WrongEnvelope,
    #[error("cannot reply to another endpoint's command")]
    ForeignCommand,
    #[error("journal: {0}")]
    Journal(#[from] Box<dyn Error + Send + Sync>),
}

type ResultOf<T> = Result<T, ChannelError>;

/// Host-owned registrations and typed access to the durable streams.
/// Re-register the same declarations at startup before consuming old entries.
/// Only trusted core code should receive this handle or the raw journal.
pub struct Channels {
    journal: Arc<dyn Journal>,
    validator: Arc<dyn Validator>,
    plugins: BTreeMap<String, Arc<PluginRegistration>>,
}

impl Channels {
    pub fn new(journal: Arc<dyn Journal>, validator: Arc<dyn Validator>) -> Self {
        Self {
            journal,
            validator,
            plugins: BTreeMap::new(),
        }
    }

    /// Register a host-approved declaration and bind the plugin's command
    /// cursor to a stable reader ID. This is not a sandbox for in-process code.
    pub fn register(
        &mut self,
        registration: PluginRegistration,
        reader: impl Into<String>,
    ) -> ResultOf<PluginEndpoint> {
        if self.plugins.contains_key(&registration.plugin) {
            return Err(ChannelError::Registration("duplicate plugin"));
        }
        let mut nodes = HashSet::new();
        for node in &registration.nodes {
            if node.key.plugin != registration.plugin || !nodes.insert(&node.key.name) {
                return Err(ChannelError::Registration("foreign or duplicate node key"));
            }
        }
        let registration = Arc::new(registration);
        self.plugins
            .insert(registration.plugin.clone(), Arc::clone(&registration));
        Ok(PluginEndpoint {
            reader: self.reader(&registration, Direction::Outbound, reader.into()),
            registration,
            validator: Arc::clone(&self.validator),
        })
    }

    pub fn registrations(&self) -> impl Iterator<Item = &PluginRegistration> {
        self.plugins.values().map(Arc::as_ref)
    }

    pub fn core_reader(&self, plugin: &str, reader: impl Into<String>) -> ResultOf<CoreReader> {
        let registration = self.plugin(plugin)?;
        Ok(CoreReader {
            reader: self.reader(registration, Direction::Inbound, reader.into()),
            registration: Arc::clone(registration),
            validator: Arc::clone(&self.validator),
        })
    }

    /// Validate command inputs before atomically publishing the transition.
    /// The executor remains responsible for approval and invocation policy.
    pub async fn commit(&self, transition: Transition) -> ResultOf<CommitOutcome> {
        for command in &transition.outbox {
            let registration = self.plugin(&command.node.plugin)?;
            let node = find_node(registration, &command.node.name)?;
            check_bindings(&*self.validator, &node.inputs, &command.inputs)?;
        }
        Ok(self.journal.commit(transition).await?)
    }

    fn plugin(&self, plugin: &str) -> ResultOf<&Arc<PluginRegistration>> {
        self.plugins
            .get(plugin)
            .ok_or_else(|| ChannelError::UnknownPlugin(plugin.into()))
    }

    fn reader(
        &self,
        registration: &PluginRegistration,
        direction: Direction,
        reader: String,
    ) -> Reader {
        Reader {
            journal: Arc::clone(&self.journal),
            key: CursorKey {
                reader,
                stream: StreamKey {
                    plugin: registration.plugin.clone(),
                    direction,
                },
            },
        }
    }
}

#[derive(Clone)]
struct Reader {
    journal: Arc<dyn Journal>,
    key: CursorKey,
}

impl Reader {
    async fn cursor(&self) -> ResultOf<u64> {
        Ok(self.journal.cursor(self.key.clone()).await?)
    }

    async fn read_after(&self, after: u64, limit: usize) -> ResultOf<Vec<Envelope>> {
        let envelopes = self
            .journal
            .read_after(self.key.stream.clone(), after, limit)
            .await?;
        if envelopes
            .iter()
            .any(|envelope| envelope.stream != self.key.stream)
        {
            return Err(ChannelError::WrongEnvelope);
        }
        Ok(envelopes)
    }

    fn advance(&self, expected: u64, through: u64) -> CursorAdvance {
        CursorAdvance {
            key: self.key.clone(),
            expected,
            through,
        }
    }

    async fn acknowledge(&self, expected: u64, through: u64) -> ResultOf<bool> {
        Ok(self
            .journal
            .advance_cursor(self.advance(expected, through))
            .await?)
    }
}

/// A plugin can only read its own commands and publish its own replies/events.
#[derive(Clone)]
pub struct PluginEndpoint {
    reader: Reader,
    registration: Arc<PluginRegistration>,
    validator: Arc<dyn Validator>,
}

impl PluginEndpoint {
    pub async fn cursor(&self) -> ResultOf<u64> {
        self.reader.cursor().await
    }

    pub async fn read_after(&self, after: u64, limit: usize) -> ResultOf<Vec<ReceivedCommand>> {
        self.reader
            .read_after(after, limit)
            .await?
            .into_iter()
            .map(|envelope| {
                let Payload::Command {
                    invocation,
                    node,
                    inputs,
                } = envelope.payload
                else {
                    return Err(ChannelError::WrongEnvelope);
                };
                let schema = find_node(&self.registration, &node)?;
                check_bindings(&*self.validator, &schema.inputs, &inputs)?;
                Ok(ReceivedCommand {
                    registration: Arc::clone(&self.registration),
                    sequence: envelope.sequence,
                    invocation,
                    node,
                    inputs,
                })
            })
            .collect()
    }

    /// Acknowledge a handled prefix, normally after any reply is durable.
    /// A crash between reply and acknowledgment can replay the command.
    pub async fn acknowledge(&self, expected: u64, through: u64) -> ResultOf<bool> {
        self.reader.acknowledge(expected, through).await
    }

    /// Acknowledge a command inside a trusted host SQLite transaction on the
    /// same database as this endpoint. The caller owns commit and rollback.
    pub fn acknowledge_in(
        &self,
        tx: &rusqlite::Transaction<'_>,
        expected: u64,
        through: u64,
    ) -> ResultOf<bool> {
        let advance = self.reader.advance(expected, through);
        sqlite::validate_advance(&advance).map_err(|e| ChannelError::Journal(e.into()))?;
        sqlite::advance_cursor(tx, &advance).map_err(|e| ChannelError::Journal(e.into()))
    }

    /// Echo the journal command's invocation and validate against its outputs.
    /// Returns the assigned inbound sequence after durable publication.
    pub async fn reply(&self, command: &ReceivedCommand, outcome: NodeOutcome) -> ResultOf<u64> {
        self.append(self.reply_payload(command, outcome)?).await
    }

    /// Like `reply`, but append on the same SQLite transaction as plugin state.
    pub fn reply_in(
        &self,
        tx: &rusqlite::Transaction<'_>,
        command: &ReceivedCommand,
        outcome: NodeOutcome,
    ) -> ResultOf<u64> {
        self.append_in(tx, self.reply_payload(command, outcome)?)
    }

    fn reply_payload(&self, command: &ReceivedCommand, outcome: NodeOutcome) -> ResultOf<Payload> {
        if !Arc::ptr_eq(&self.registration, &command.registration) {
            return Err(ChannelError::ForeignCommand);
        }
        if let NodeOutcome::Succeeded { outputs } = &outcome {
            let schema = find_node(&self.registration, &command.node)?;
            check_bindings(&*self.validator, &schema.outputs, outputs)?;
        }
        Ok(Payload::Result {
            invocation: command.invocation.clone(),
            outcome,
        })
    }

    pub async fn publish_event(
        &self,
        event: EventName,
        run: Option<RunId>,
        value: Value,
    ) -> ResultOf<u64> {
        check_event(&self.registration, &*self.validator, &event, &value)?;
        self.append(Payload::Event { event, run, value }).await
    }

    /// Like `publish_event`, but append on the same SQLite transaction as
    /// plugin state. The caller must use the database of this endpoint.
    pub fn publish_event_in(
        &self,
        tx: &rusqlite::Transaction<'_>,
        event: EventName,
        run: Option<RunId>,
        value: Value,
    ) -> ResultOf<u64> {
        check_event(&self.registration, &*self.validator, &event, &value)?;
        self.append_in(tx, Payload::Event { event, run, value })
    }

    fn inbound_stream(&self) -> StreamKey {
        StreamKey {
            plugin: self.registration.plugin.clone(),
            direction: Direction::Inbound,
        }
    }

    fn append_in(&self, tx: &rusqlite::Transaction<'_>, payload: Payload) -> ResultOf<u64> {
        sqlite::insert_message(tx, &self.inbound_stream(), &payload)
            .map_err(|e| ChannelError::Journal(e.into()))
    }

    async fn append(&self, payload: Payload) -> ResultOf<u64> {
        Ok(self
            .reader
            .journal
            .append(self.inbound_stream(), payload)
            .await?
            .sequence)
    }
}

/// A command received from the journal, not constructible from plugin data.
#[derive(Debug)]
pub struct ReceivedCommand {
    registration: Arc<PluginRegistration>,
    sequence: u64,
    invocation: InvocationRef,
    node: String,
    inputs: Bindings,
}

impl ReceivedCommand {
    pub fn sequence(&self) -> u64 {
        self.sequence
    }
    pub fn invocation(&self) -> &InvocationRef {
        &self.invocation
    }
    pub fn node(&self) -> &str {
        &self.node
    }
    pub fn inputs(&self) -> &Bindings {
        &self.inputs
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inbound {
    Result {
        invocation: InvocationRef,
        outcome: NodeOutcome,
    },
    Event {
        event: EventName,
        run: Option<RunId>,
        value: Value,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Received {
    pub sequence: u64,
    pub message: Inbound,
}

/// One core reader of one plugin's inbound stream. A result is only a
/// candidate completion until the executor matches it to the pending phase,
/// invocation and expected plugin and validates against the expected outputs.
#[derive(Clone)]
pub struct CoreReader {
    reader: Reader,
    registration: Arc<PluginRegistration>,
    validator: Arc<dyn Validator>,
}

impl CoreReader {
    pub fn stream(&self) -> &StreamKey {
        &self.reader.key.stream
    }

    pub async fn cursor(&self) -> ResultOf<u64> {
        self.reader.cursor().await
    }

    pub async fn read_after(&self, after: u64, limit: usize) -> ResultOf<Vec<Received>> {
        self.reader
            .read_after(after, limit)
            .await?
            .into_iter()
            .map(|envelope| {
                let message = match envelope.payload {
                    Payload::Command { .. } => return Err(ChannelError::WrongEnvelope),
                    Payload::Result {
                        invocation,
                        outcome,
                    } => Inbound::Result {
                        invocation,
                        outcome,
                    },
                    Payload::Event { event, run, value } => {
                        check_event(&self.registration, &*self.validator, &event, &value)?;
                        Inbound::Event { event, run, value }
                    }
                };
                Ok(Received {
                    sequence: envelope.sequence,
                    message,
                })
            })
            .collect()
    }

    /// Include in a transition when applying an inbound message to a run.
    pub fn advance(&self, expected: u64, through: u64) -> CursorAdvance {
        self.reader.advance(expected, through)
    }

    /// For a handled prefix that does not change a checkpoint.
    pub async fn acknowledge(&self, expected: u64, through: u64) -> ResultOf<bool> {
        self.reader.acknowledge(expected, through).await
    }
}

fn find_node<'a>(
    registration: &'a PluginRegistration,
    name: &str,
) -> ResultOf<&'a NodeRegistration> {
    registration
        .nodes
        .iter()
        .find(|node| node.key.name == name)
        .ok_or_else(|| ChannelError::UnknownNode(name.into()))
}

fn check_bindings(validator: &dyn Validator, ports: &Ports, bindings: &Bindings) -> ResultOf<()> {
    validator
        .validate_bindings(ports, bindings)
        .map_err(ChannelError::InvalidValue)
}

fn check_event(
    registration: &PluginRegistration,
    validator: &dyn Validator,
    event: &str,
    value: &Value,
) -> ResultOf<()> {
    let schema = registration
        .events
        .get(event)
        .ok_or_else(|| ChannelError::UnknownEvent(event.into()))?;
    validator
        .validate_value(schema, value)
        .map_err(ChannelError::InvalidValue)
}
