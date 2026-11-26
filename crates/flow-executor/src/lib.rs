#![doc = include_str!("../README.md")]

mod plan;
mod slots;
mod state;
pub use slots::{CheckedSlot, SlotLookupError};

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error as StdError,
    fmt,
    sync::Arc,
};

use cynosure_contract::{
    approval::{ApprovalDecision, ApprovalRequest, ApprovalVerdict},
    channel::{Direction, Envelope, NodeOutcome, Payload, RunId, StreamKey},
    flow::{ControlRoute, Flow, Node, NodeId, Trigger},
    journal::{CommitOutcome, CursorAdvance, CursorKey, Journal, OutboundCommand, Transition},
    memory::MemoryWriter,
    plugin::{NodeRegistration, NodeSlotRequirements, PluginRegistration},
    slot::{Slot, SlotName, SlotSelector, SlotTypeId, SlotWriter},
    think::{Think, ThinkRequest},
    types::{Bindings, DurationValue, EntityId, Ports, Type, Value},
};
use plan::{Catalog, Plan, Requirements};
use state::{Phase, State, Wait};

pub type Result<T> = std::result::Result<T, Error>;

type AdapterError = Box<dyn StdError + Send + Sync>;

#[derive(Debug)]
pub enum Error {
    Validation(String),
    MissingRun,
    Conflict,
    CatalogChanged,
    Journal(AdapterError),
    Think(AdapterError),
    Memory(AdapterError),
    SlotWrite(AdapterError),
    Slot(SlotLookupError),
    Checkpoint(serde_json::Error),
    Invariant(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(reason) => write!(f, "validation failed: {reason}"),
            Self::MissingRun => f.write_str("no such run"),
            Self::Conflict => f.write_str("concurrent transition; reload before retrying"),
            Self::CatalogChanged => {
                f.write_str("accepted registrations changed since the run started")
            }
            Self::Journal(err) => write!(f, "journal: {err}"),
            Self::Think(err) => write!(f, "think: {err}"),
            Self::Memory(err) => write!(f, "memory: {err}"),
            Self::SlotWrite(err) => write!(f, "slot write: {err}"),
            Self::Slot(err) => write!(f, "{err}"),
            Self::Checkpoint(err) => write!(f, "checkpoint: {err}"),
            Self::Invariant(reason) => write!(f, "executor invariant: {reason}"),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Journal(err) | Self::Think(err) | Self::Memory(err) | Self::SlotWrite(err) => {
                Some(err.as_ref())
            }
            Self::Slot(err) => Some(err),
            Self::Checkpoint(err) => Some(err),
            _ => None,
        }
    }
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Validation(message.into())
}

/// Host-owned checks. Use the base-types crate for value and component semantics.
/// These hooks may inspect host state but must not present approvals or execute actions.
pub trait Semantics: Send + Sync {
    /// Validate schema/plan semantics and component compatibility at composition time.
    fn validate_flow(
        &self,
        flow: &Flow,
        registrations: &BTreeMap<String, PluginRegistration>,
    ) -> std::result::Result<(), String>;
    fn validate_value(&self, schema: &Type, value: &Value) -> std::result::Result<(), String>;
    /// Recheck concrete entity inputs immediately before use.
    fn validate_components(
        &self,
        node: &NodeRegistration,
        inputs: &Bindings,
    ) -> std::result::Result<(), String>;
    /// Resolve a nominal ID using the trusted catalog, not the flow schema.
    fn slot_schema(&self, id: &SlotTypeId) -> std::result::Result<Type, SlotLookupError> {
        Err(SlotLookupError::Invalid(format!("no slot schema for {id}")))
    }
    /// Take a fresh user-scoped snapshot and resolve by nominal ID and exact name.
    /// Only a valid lookup with no matching slot returns None.
    fn resolve_slot(
        &self,
        _entity: &EntityId,
        _selector: &SlotSelector,
    ) -> std::result::Result<Option<(SlotName, Slot)>, SlotLookupError> {
        Err(SlotLookupError::Invalid(
            "slot lookup is not installed".into(),
        ))
    }
    /// Prepare the exact command for a slot-requiring capability, whether or not
    /// it requires approval. Use the checked values, never resolve them again.
    /// Reject unless the dispatcher consumes the returned literals or immutable
    /// versioned references without looking up a mutable effective destination.
    fn freeze_slot_command(
        &self,
        _node: &NodeRegistration,
        _inputs: &Bindings,
        _slots: &[CheckedSlot],
    ) -> std::result::Result<Bindings, String> {
        Err("no freeze policy for slot-backed command".into())
    }
    /// Both times are UTC Unix milliseconds. Reject unsupported units, negative delays and overflow.
    fn timer_deadline(
        &self,
        now_ms: i64,
        delay: &DurationValue,
    ) -> std::result::Result<i64, String>;
    /// Return typed command inputs that fully determine the action (including effective
    /// recipients), or reject it. Never leave mutable aliases/defaults for the plugin
    /// to resolve at dispatch. A versioned immutable reference is acceptable only if
    /// the dispatcher honors it or fails closed. There is no pass-through default.
    fn freeze_for_approval(
        &self,
        node: &NodeRegistration,
        inputs: &Bindings,
    ) -> std::result::Result<Bindings, String>;
}

pub enum Start {
    Manual(Bindings),
    /// A tick already validated and selected by the host scheduler.
    Schedule,
    /// Consume the next unscoped event from a stable host-selected trigger reader.
    PluginEvent {
        reader: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Ready { node: NodeId },
    AwaitingEvent { plugin: String, event: String },
    AwaitingTimer { deadline_ms: i64 },
    AwaitingReply { request: ApprovalRequest },
    AwaitingApproval(ApprovalRequest),
    Completed { outputs: Bindings },
    Denied,
    Failed { message: String },
}

#[derive(Debug, PartialEq, Eq)]
pub struct Step {
    pub status: Status,
    /// True also when an unrelated inbound envelope was durably skipped.
    pub progressed: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ApprovalOutcome {
    Applied,
    Ignored,
}

struct Host {
    journal: Arc<dyn Journal>,
    semantics: Arc<dyn Semantics>,
    catalog: Catalog,
    requirements: Requirements,
}

pub struct Executor {
    host: Arc<Host>,
    think: Arc<dyn Think>,
    memory: Option<Arc<dyn MemoryWriter>>,
    slot_writer: Option<Arc<dyn SlotWriter>>,
}

/// An in-process capability, not a network API. Keep this exclusively in the
/// trusted host adapter that authenticates and authorizes approval responses.
/// Neither the executor handle nor inbound plugin streams can submit decisions.
pub struct ApprovalIngress {
    host: Arc<Host>,
}

impl Executor {
    /// Wire accepted registrations, not registrations supplied by a flow author.
    pub fn wire(
        journal: Arc<dyn Journal>,
        think: Arc<dyn Think>,
        semantics: Arc<dyn Semantics>,
        registrations: impl IntoIterator<Item = PluginRegistration>,
    ) -> Result<(Self, ApprovalIngress)> {
        Self::wire_with_slot_requirements(journal, think, semantics, registrations, [])
    }

    /// Stage trusted slot requirements alongside accepted registrations.
    pub fn wire_with_slot_requirements(
        journal: Arc<dyn Journal>,
        think: Arc<dyn Think>,
        semantics: Arc<dyn Semantics>,
        registrations: impl IntoIterator<Item = PluginRegistration>,
        slot_requirements: impl IntoIterator<Item = NodeSlotRequirements>,
    ) -> Result<(Self, ApprovalIngress)> {
        let mut catalog = Catalog::new();
        for plugin in registrations {
            let mut names = BTreeSet::new();
            for node in &plugin.nodes {
                if node.key.plugin != plugin.plugin || !names.insert(&node.key.name) {
                    return Err(invalid(format!("invalid registration for {:?}", node.key)));
                }
                for req in &node.component_requirements {
                    if node.inputs.get(&req.input) != Some(&Type::EntityRef) {
                        return Err(invalid(format!(
                            "component requirement on non-entity input: {:?}",
                            node.key
                        )));
                    }
                }
            }
            if catalog.insert(plugin.plugin.clone(), plugin).is_some() {
                return Err(invalid("duplicate plugin registration"));
            }
        }
        let requirements =
            slots::register_requirements(&catalog, semantics.as_ref(), slot_requirements)?;
        let host = Arc::new(Host {
            journal,
            semantics,
            catalog,
            requirements,
        });
        Ok((
            Self {
                host: host.clone(),
                think,
                memory: None,
                slot_writer: None,
            },
            ApprovalIngress { host },
        ))
    }

    /// Install a writer scoped by the host to the same user as the journal.
    pub fn with_memory_writer(mut self, writer: Arc<dyn MemoryWriter>) -> Self {
        self.memory = Some(writer);
        self
    }

    /// Install a slot writer scoped to the same user as the journal and reader.
    pub fn with_slot_writer(mut self, writer: Arc<dyn SlotWriter>) -> Self {
        self.slot_writer = Some(writer);
        self
    }

    fn check_writer_wiring(&self, flow: &Flow) -> Result<()> {
        if self.memory.is_none()
            && flow
                .nodes
                .values()
                .any(|n| matches!(n, Node::MemoryWrite { .. }))
        {
            return Err(invalid("flow requires a memory writer"));
        }
        if self.slot_writer.is_none()
            && flow
                .nodes
                .values()
                .any(|n| matches!(n, Node::SlotWrite { .. }))
        {
            return Err(invalid("flow requires a slot writer"));
        }
        Ok(())
    }

    pub fn validate_flow(&self, flow: Flow) -> Result<()> {
        self.compile(flow).map(|_| ())
    }

    fn compile(&self, flow: Flow) -> Result<Plan> {
        self.check_writer_wiring(&flow)?;
        Plan::compile(
            flow,
            &self.host.catalog,
            &self.host.requirements,
            self.host.semantics.as_ref(),
        )
    }

    /// Create a run; never reuse its ID, including after terminal completion.
    pub async fn start(&self, run: RunId, flow: Flow, start: Start) -> Result<Status> {
        let plan = self.compile(flow)?;
        let (inputs, cursors) = match (&plan.flow.trigger, start) {
            (Trigger::Manual, Start::Manual(inputs)) => (inputs, vec![]),
            (Trigger::Schedule { .. }, Start::Schedule) => (Bindings::new(), vec![]),
            (Trigger::PluginEvent { plugin, event }, Start::PluginEvent { reader }) => {
                if reader.starts_with("flow-executor/") {
                    return Err(invalid("trigger reader uses reserved flow-executor prefix"));
                }
                let Some((envelope, cursor)) = self.host.next_inbound(reader, plugin).await? else {
                    return Err(invalid("no trigger event available"));
                };
                match envelope.payload {
                    Payload::Event {
                        event: name,
                        run: None,
                        value,
                    } if &name == event => {
                        (Bindings::from([("event".into(), value)]), vec![cursor])
                    }
                    _ => return Err(invalid("next envelope is not the trigger event")),
                }
            }
            _ => return Err(invalid("start does not match flow trigger")),
        };
        let node = plan.flow.entry.clone();
        self.host
            .validate_bindings(&plan.ports(&plan.flow.nodes[&node])?.0, &inputs)?;
        self.host
            .required_slots(&plan, &plan.flow.nodes[&node], &inputs)?;
        let state = State::new(plan, node, inputs);
        self.host.commit(run, None, &state, vec![], cursors).await?;
        Ok(state.status())
    }

    pub async fn runs(&self) -> Result<Vec<RunId>> {
        self.host
            .journal
            .checkpoint_runs()
            .await
            .map_err(Error::Journal)
    }

    pub async fn status(&self, run: &RunId) -> Result<Status> {
        let (_, state) = self.host.load(run).await?.ok_or(Error::MissingRun)?;
        Ok(state.status())
    }

    /// Perform at most one durable transition. The host drives polling and wakeups.
    pub async fn poll(&self, run: &RunId, now_ms: i64) -> Result<Step> {
        let (rev, mut state) = self.host.load(run).await?.ok_or(Error::MissingRun)?;
        let Phase::Active { node, inputs, wait } = &state.phase else {
            return Ok(Step {
                status: state.status(),
                progressed: false,
            });
        };
        let mut outbox = vec![];
        let mut cursors = vec![];
        let progressed = match wait {
            Wait::Ready => {
                let node = node.clone();
                let inputs = inputs.clone();
                self.activate(run, now_ms, &mut state, node, inputs, &mut outbox)
                    .await?;
                true
            }
            Wait::Approval(_) | Wait::SlotApproval { .. } => false,
            Wait::Timer { deadline_ms } if now_ms >= *deadline_ms => {
                state.complete(ControlRoute::Next, Bindings::new())?;
                true
            }
            Wait::Timer { .. } => false,
            Wait::Reply(request) => {
                let reader = format!("flow-executor/reply/{}", run.0);
                if let Some((envelope, cursor)) =
                    self.host.next_inbound(reader, &request.node.plugin).await?
                {
                    if let Payload::Result {
                        invocation,
                        outcome,
                    } = envelope.payload
                        && invocation == request.invocation
                    {
                        match outcome {
                            NodeOutcome::Succeeded { outputs } => {
                                let ports = &state.plan.registration(&request.node)?.outputs;
                                match self.host.validate_bindings(ports, &outputs) {
                                    Ok(()) => state.complete(ControlRoute::Next, outputs)?,
                                    Err(err) => state.fail(err.to_string()),
                                }
                            }
                            NodeOutcome::Failed { message } => state.fail(message),
                        }
                    }
                    cursors.push(cursor);
                    true
                } else {
                    false
                }
            }
            Wait::Event { plugin, event } => {
                let reader = format!("flow-executor/event/{}", run.0);
                if let Some((envelope, cursor)) = self.host.next_inbound(reader, plugin).await? {
                    if let Payload::Event {
                        event: name,
                        run: Some(scope),
                        value,
                    } = envelope.payload
                        && scope == *run
                        && name == *event
                    {
                        let schema = state.plan.event(plugin, event)?;
                        match self.host.semantics.validate_value(schema, &value) {
                            Ok(()) => state.complete(
                                ControlRoute::Next,
                                Bindings::from([("event".into(), value)]),
                            )?,
                            Err(err) => state.fail(err),
                        }
                    }
                    cursors.push(cursor);
                    true
                } else {
                    false
                }
            }
        };
        if progressed {
            self.host
                .commit(run.clone(), Some(rev), &state, outbox, cursors)
                .await?;
        }
        Ok(Step {
            status: state.status(),
            progressed,
        })
    }

    async fn activate(
        &self,
        run: &RunId,
        now_ms: i64,
        state: &mut State,
        id: NodeId,
        inputs: Bindings,
        outbox: &mut Vec<OutboundCommand>,
    ) -> Result<()> {
        let node = &state.plan.flow.nodes[&id];
        let (input_ports, output_ports) = state.plan.ports(node)?;
        self.host.validate_bindings(&input_ports, &inputs)?;
        match node {
            Node::Think { spec } => {
                let value = self
                    .think
                    .think(ThinkRequest {
                        invocation: state.invocation(run),
                        spec: spec.clone(),
                        inputs,
                    })
                    .await
                    .map_err(Error::Think)?;
                self.host
                    .semantics
                    .validate_value(&spec.response, &value)
                    .map_err(Error::Validation)?;
                state.complete(
                    ControlRoute::Next,
                    Bindings::from([("result".into(), value)]),
                )?;
            }
            Node::MemoryWrite { spec } => {
                let writer = self
                    .memory
                    .as_ref()
                    .ok_or_else(|| invalid("flow requires a memory writer"))?;
                let request = spec
                    .bind(inputs)
                    .ok_or(Error::Invariant("validated memory inputs"))?;
                let event = writer
                    .write(state.invocation(run), request)
                    .await
                    .map_err(Error::Memory)?;
                // If checkpoint commit fails, the same activation can be replayed.
                state.complete(
                    ControlRoute::Next,
                    Bindings::from([("event".into(), Value::Number(event.into()))]),
                )?;
            }
            Node::SlotRead { spec } => {
                let Value::EntityRef(entity) = &inputs["entity"] else {
                    return Err(Error::Invariant("validated slot read inputs"));
                };
                let slot = self
                    .host
                    .resolve_slot(&state.plan, entity, &spec.selector)?;
                let outputs = Bindings::from([(
                    "value".into(),
                    Value::Optional(slot.map(|(_, slot)| Box::new(slot.value))),
                )]);
                self.host.validate_bindings(&output_ports, &outputs)?;
                state.complete(ControlRoute::Next, outputs)?;
            }
            Node::SlotWrite { spec } => {
                let writer = self
                    .slot_writer
                    .as_ref()
                    .ok_or_else(|| invalid("flow requires a slot writer"))?;
                let request = spec
                    .bind(inputs)
                    .ok_or(Error::Invariant("validated slot write inputs"))?;
                let outputs = writer
                    .write(state.invocation(run), request)
                    .await
                    .map_err(Error::SlotWrite)?
                    .into_bindings();
                self.host.validate_bindings(&output_ports, &outputs)?;
                state.complete(ControlRoute::Next, outputs)?;
            }
            Node::Branch => {
                let route = match inputs.get("condition") {
                    Some(Value::Bool(true)) => ControlRoute::True,
                    Some(Value::Bool(false)) => ControlRoute::False,
                    _ => return Err(invalid("branch condition must be Bool")),
                };
                state.complete(route, Bindings::new())?;
            }
            Node::Timer { delay } => {
                let deadline_ms = self
                    .host
                    .semantics
                    .timer_deadline(now_ms, delay)
                    .map_err(Error::Validation)?;
                if deadline_ms < now_ms {
                    return Err(invalid("timer deadline precedes start"));
                }
                state.set_wait(Wait::Timer { deadline_ms });
            }
            Node::WaitForEvent { plugin, event } => state.set_wait(Wait::Event {
                plugin: plugin.clone(),
                event: event.clone(),
            }),
            Node::Plugin {
                node: key,
                add_approval,
            }
            | Node::PluginWithSlots {
                node: key,
                add_approval,
                ..
            } => {
                let reg = state.plan.registration(key)?;
                self.host.components(reg, &inputs)?;
                let slots = self.host.required_slots(&state.plan, node, &inputs)?;
                let mut request = ApprovalRequest {
                    invocation: state.invocation(run),
                    node: key.clone(),
                    inputs,
                };
                let needs_approval = reg.approval.requires_approval(*add_approval);
                if !slots.is_empty() {
                    request.inputs = self
                        .host
                        .semantics
                        .freeze_slot_command(reg, &request.inputs, &slots)
                        .map_err(Error::Validation)?;
                } else if needs_approval {
                    request.inputs = self
                        .host
                        .semantics
                        .freeze_for_approval(reg, &request.inputs)
                        .map_err(Error::Validation)?;
                }
                if needs_approval || !slots.is_empty() {
                    self.host.validate_bindings(&reg.inputs, &request.inputs)?;
                    self.host.components(reg, &request.inputs)?;
                }
                if needs_approval {
                    state.set_wait(if slots.is_empty() {
                        Wait::Approval(request)
                    } else {
                        Wait::SlotApproval {
                            request,
                            names: slots.into_iter().map(|s| s.name).collect(),
                        }
                    });
                } else {
                    outbox.push(command(&request));
                    state.set_wait(Wait::Reply(request));
                }
            }
        }
        Ok(())
    }
}

impl ApprovalIngress {
    /// Call only after authorizing the responder for the exact previously
    /// presented request. Pass that trusted snapshot, not client-supplied inputs.
    /// A conflict or journal error is not a durable acknowledgment; reload/retry.
    pub async fn decide(
        &self,
        presented: &ApprovalRequest,
        verdict: ApprovalVerdict,
    ) -> Result<ApprovalOutcome> {
        let run = &presented.invocation.run;
        let Some((rev, mut state)) = self.host.load(run).await? else {
            return Ok(ApprovalOutcome::Ignored);
        };
        let Phase::Active { node, inputs, wait } = &state.phase else {
            return Ok(ApprovalOutcome::Ignored);
        };
        let (request, expected_names) = match wait {
            Wait::Approval(request) => (request, &[][..]),
            Wait::SlotApproval { request, names } => (request, names.as_slice()),
            _ => return Ok(ApprovalOutcome::Ignored),
        };
        if request != presented {
            return Ok(ApprovalOutcome::Ignored);
        }
        let outbox = match verdict {
            ApprovalVerdict::Denied => {
                state.phase = Phase::Denied;
                vec![]
            }
            ApprovalVerdict::Approved => {
                let reg = state.plan.registration(&request.node)?;
                self.host.validate_bindings(&reg.inputs, &request.inputs)?;
                self.host.components(reg, &request.inputs)?;
                let slots =
                    self.host
                        .required_slots(&state.plan, &state.plan.flow.nodes[node], inputs)?;
                if !slots
                    .iter()
                    .map(|slot| &slot.name)
                    .eq(expected_names.iter())
                {
                    return Err(Error::Slot(SlotLookupError::Invalid(
                        "required slot selection changed since approval was requested".into(),
                    )));
                }
                // Revalidation is a gate only: dispatch the original frozen bindings.
                let outbox = vec![command(request)];
                state.set_wait(Wait::Reply(request.clone()));
                outbox
            }
        };
        state.decisions.push(ApprovalDecision {
            invocation: presented.invocation.clone(),
            verdict,
        });
        self.host
            .commit(run.clone(), Some(rev), &state, outbox, vec![])
            .await?;
        Ok(ApprovalOutcome::Applied)
    }
}

fn command(request: &ApprovalRequest) -> OutboundCommand {
    OutboundCommand {
        invocation: request.invocation.clone(),
        node: request.node.clone(),
        inputs: request.inputs.clone(),
    }
}

impl Host {
    fn validate_bindings(&self, ports: &Ports, inputs: &Bindings) -> Result<()> {
        if ports.len() != inputs.len() {
            return Err(invalid("bindings do not match declared ports"));
        }
        for (port, schema) in ports {
            let value = inputs
                .get(port)
                .ok_or_else(|| invalid(format!("missing binding for {port}")))?;
            self.semantics
                .validate_value(schema, value)
                .map_err(|reason| invalid(format!("port {port}: {reason}")))?;
        }
        Ok(())
    }

    fn components(&self, reg: &NodeRegistration, inputs: &Bindings) -> Result<()> {
        self.semantics
            .validate_components(reg, inputs)
            .map_err(Error::Validation)
    }

    async fn load(&self, run: &RunId) -> Result<Option<(u64, State)>> {
        let Some(cp) = self
            .journal
            .load_checkpoint(run.clone())
            .await
            .map_err(Error::Journal)?
        else {
            return Ok(None);
        };
        let state: State = serde_json::from_value(cp.state).map_err(Error::Checkpoint)?;
        if state
            .plan
            .catalog
            .iter()
            .any(|(plugin, pinned)| self.catalog.get(plugin) != Some(pinned))
        {
            return Err(Error::CatalogChanged);
        }
        if state
            .plan
            .catalog
            .keys()
            .any(|plugin| self.requirements.get(plugin) != state.plan.requirements.get(plugin))
        {
            return Err(Error::CatalogChanged);
        }
        for (id, schema) in &state.plan.slot_schemas {
            if &self.semantics.slot_schema(id).map_err(Error::Slot)? != schema {
                return Err(Error::CatalogChanged);
            }
        }
        Ok(Some((cp.revision, state)))
    }

    async fn commit(
        &self,
        run: RunId,
        expected_revision: Option<u64>,
        state: &State,
        outbox: Vec<OutboundCommand>,
        cursors: Vec<CursorAdvance>,
    ) -> Result<()> {
        let transition = Transition {
            run,
            expected_revision,
            state: serde_json::to_value(state).map_err(Error::Checkpoint)?,
            outbox,
            cursors,
        };
        match self
            .journal
            .commit(transition)
            .await
            .map_err(Error::Journal)?
        {
            CommitOutcome::Committed { .. } => Ok(()),
            CommitOutcome::Conflict => Err(Error::Conflict),
        }
    }

    async fn next_inbound(
        &self,
        reader: String,
        plugin: &str,
    ) -> Result<Option<(Envelope, CursorAdvance)>> {
        let stream = StreamKey {
            plugin: plugin.into(),
            direction: Direction::Inbound,
        };
        let key = CursorKey {
            reader,
            stream: stream.clone(),
        };
        let expected = self
            .journal
            .cursor(key.clone())
            .await
            .map_err(Error::Journal)?;
        let entries = self
            .journal
            .read_after(stream.clone(), expected, 1)
            .await
            .map_err(Error::Journal)?;
        let Some(envelope) = entries.into_iter().next() else {
            return Ok(None);
        };
        if envelope.stream != stream || envelope.sequence <= expected {
            return Err(Error::Invariant(
                "journal returned an envelope outside the requested stream/prefix",
            ));
        }
        let advance = CursorAdvance {
            key,
            expected,
            through: envelope.sequence,
        };
        Ok(Some((envelope, advance)))
    }
}
