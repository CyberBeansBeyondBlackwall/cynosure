use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    future::{Future, ready},
    pin::pin,
    sync::{Arc, Mutex},
    task::{Poll, Waker},
};

use cynosure_contract::{
    ContractFuture,
    approval::{ApprovalRequest, CapabilityApproval},
    channel::{Direction, Envelope, NodeOutcome, Payload, RunId, StreamKey},
    flow::Flow,
    journal::{Checkpoint, CommitOutcome, CursorAdvance, CursorKey, Journal, Transition},
    plugin::{NodeKey, NodeRegistration, PluginRegistration},
    slot::{Slot, SlotName, SlotSelector, SlotTypeId, Slots},
    think::{Think, ThinkRequest},
    types::{Bindings, DurationValue, EntityId, Ports, Type, Value},
};
use cynosure_flow_executor::{
    ApprovalIngress, CheckedSlot, Executor, Semantics, SlotLookupError, Status,
};

pub fn run<T>(future: impl Future<Output = T>) -> T {
    match pin!(future).poll(&mut std::task::Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("test doubles must complete synchronously"),
    }
}

#[derive(Default)]
struct Stored {
    checkpoints: HashMap<RunId, Checkpoint>,
    cursors: HashMap<CursorKey, u64>,
    streams: HashMap<StreamKey, Vec<Envelope>>,
    conflict_next: bool,
    transitions: Vec<Transition>,
}

impl Stored {
    fn append(&mut self, stream: StreamKey, payload: Payload) -> Envelope {
        let log = self.streams.entry(stream.clone()).or_default();
        let entry = Envelope {
            stream,
            sequence: log.len() as u64 + 1,
            payload,
        };
        log.push(entry.clone());
        entry
    }

    fn apply_cursor(&mut self, advance: CursorAdvance) {
        assert!(advance.through > advance.expected);
        assert!(
            self.streams[&advance.key.stream]
                .iter()
                .any(|e| e.sequence == advance.through)
        );
        self.cursors.insert(advance.key, advance.through);
    }
}

#[derive(Default)]
pub struct MemoryJournal(Mutex<Stored>);

impl Journal for MemoryJournal {
    fn append(&self, stream: StreamKey, payload: Payload) -> ContractFuture<'_, Envelope> {
        assert_eq!(stream.direction, Direction::Inbound);
        assert!(!matches!(payload, Payload::Command { .. }));
        Box::pin(ready(Ok(self.0.lock().unwrap().append(stream, payload))))
    }
    fn read_after(
        &self,
        stream: StreamKey,
        after: u64,
        limit: usize,
    ) -> ContractFuture<'_, Vec<Envelope>> {
        let entries = self
            .0
            .lock()
            .unwrap()
            .streams
            .get(&stream)
            .into_iter()
            .flatten()
            .filter(|e| e.sequence > after)
            .take(limit)
            .cloned()
            .collect();
        Box::pin(ready(Ok(entries)))
    }
    fn cursor(&self, key: CursorKey) -> ContractFuture<'_, u64> {
        Box::pin(ready(Ok(*self
            .0
            .lock()
            .unwrap()
            .cursors
            .get(&key)
            .unwrap_or(&0))))
    }
    fn advance_cursor(&self, advance: CursorAdvance) -> ContractFuture<'_, bool> {
        let mut stored = self.0.lock().unwrap();
        let matches = stored.cursors.get(&advance.key).copied().unwrap_or(0) == advance.expected;
        if matches {
            stored.apply_cursor(advance);
        }
        Box::pin(ready(Ok(matches)))
    }
    fn load_checkpoint(&self, run: RunId) -> ContractFuture<'_, Option<Checkpoint>> {
        Box::pin(ready(Ok(self
            .0
            .lock()
            .unwrap()
            .checkpoints
            .get(&run)
            .cloned())))
    }
    fn checkpoint_runs(&self) -> ContractFuture<'_, Vec<RunId>> {
        Box::pin(ready(Ok(self
            .0
            .lock()
            .unwrap()
            .checkpoints
            .keys()
            .cloned()
            .collect())))
    }
    fn commit(&self, transition: Transition) -> ContractFuture<'_, CommitOutcome> {
        let mut stored = self.0.lock().unwrap();
        let matches = !std::mem::take(&mut stored.conflict_next)
            && stored
                .checkpoints
                .get(&transition.run)
                .map(|cp| cp.revision)
                == transition.expected_revision
            && transition
                .cursors
                .iter()
                .all(|c| stored.cursors.get(&c.key).copied().unwrap_or(0) == c.expected);
        if !matches {
            return Box::pin(ready(Ok(CommitOutcome::Conflict)));
        }
        let revision = transition.expected_revision.unwrap_or(0) + 1;
        for command in &transition.outbox {
            assert_eq!(command.invocation.run, transition.run);
            stored.append(
                stream(&command.node.plugin, Direction::Outbound),
                Payload::Command {
                    invocation: command.invocation.clone(),
                    node: command.node.name.clone(),
                    inputs: command.inputs.clone(),
                },
            );
        }
        for advance in transition.cursors.iter().cloned() {
            stored.apply_cursor(advance);
        }
        stored.checkpoints.insert(
            transition.run.clone(),
            Checkpoint {
                run: transition.run.clone(),
                revision,
                state: transition.state.clone(),
            },
        );
        stored.transitions.push(transition);
        Box::pin(ready(Ok(CommitOutcome::Committed { revision })))
    }
}

fn stream(plugin: &str, direction: Direction) -> StreamKey {
    StreamKey {
        plugin: plugin.into(),
        direction,
    }
}

impl MemoryJournal {
    pub fn inbound(&self, plugin: &str, payload: Payload) -> Envelope {
        run(self.append(stream(plugin, Direction::Inbound), payload)).unwrap()
    }

    pub fn outbound(&self, plugin: &str) -> Vec<Payload> {
        run(self.read_after(stream(plugin, Direction::Outbound), 0, usize::MAX))
            .unwrap()
            .into_iter()
            .map(|env| env.payload)
            .collect()
    }

    pub fn reply(&self, plugin: &str, request: &ApprovalRequest, outputs: Bindings) {
        self.inbound(
            plugin,
            Payload::Result {
                invocation: request.invocation.clone(),
                outcome: NodeOutcome::Succeeded { outputs },
            },
        );
    }

    pub fn conflict(&self) {
        self.0.lock().unwrap().conflict_next = true;
    }
    pub fn last(&self) -> Transition {
        self.0.lock().unwrap().transitions.last().unwrap().clone()
    }
}

#[derive(Default)]
pub struct Model {
    pub responses: Mutex<VecDeque<Value>>,
    pub calls: Mutex<Vec<ThinkRequest>>,
}

impl Think for Model {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        self.calls.lock().unwrap().push(request);
        Box::pin(ready(Ok(self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected model call"))))
    }
}

pub struct Domain {
    pub recipient: Mutex<Option<EntityId>>,
    pub slots: Mutex<Slots>,
    pub allow_slot_dispatch: Mutex<bool>,
}

impl Default for Domain {
    fn default() -> Self {
        Self {
            recipient: Mutex::new(Some(EntityId("fixed:committee@example.invalid".into()))),
            slots: Mutex::default(),
            allow_slot_dispatch: Mutex::default(),
        }
    }
}

impl Semantics for Domain {
    fn validate_flow(
        &self,
        flow: &Flow,
        _: &BTreeMap<String, PluginRegistration>,
    ) -> Result<(), String> {
        if flow.nodes.contains_key("forbidden") {
            return Err("component unavailable at composition".into());
        }
        Ok(())
    }
    fn validate_value(&self, schema: &Type, value: &Value) -> Result<(), String> {
        match (schema, value) {
            (Type::Text, Value::Text(_))
            | (Type::Bool, Value::Bool(_))
            | (Type::Number, Value::Number(_))
            | (Type::EntityRef, Value::EntityRef(_)) => Ok(()),
            (Type::Optional(_), Value::Optional(None)) => Ok(()),
            (Type::Optional(inner), Value::Optional(Some(value))) => {
                self.validate_value(inner, value)
            }
            (Type::Duration, Value::Duration(delay))
                if delay.unit == "milliseconds"
                    && delay.amount.as_i64().is_some_and(|n| n >= 0) =>
            {
                Ok(())
            }
            _ => Err("unsupported or wrong value".into()),
        }
    }
    fn slot_schema(&self, id: &SlotTypeId) -> Result<Type, SlotLookupError> {
        match id.0.as_str() {
            "Text" | "Endpoint" => Ok(Type::Text),
            _ => Err(SlotLookupError::Invalid("unknown type".into())),
        }
    }
    fn resolve_slot(
        &self,
        entity: &EntityId,
        selector: &SlotSelector,
    ) -> Result<Option<(SlotName, Slot)>, SlotLookupError> {
        if entity.0 != "committee" {
            return Err(SlotLookupError::Invalid("unknown entity".into()));
        }
        let slots = self.slots.lock().unwrap();
        let found: Vec<_> = slots
            .iter()
            .filter(|(name, slot)| {
                slot.type_id == selector.type_id
                    && selector.name.as_ref().is_none_or(|wanted| wanted == *name)
            })
            .collect();
        match found.as_slice() {
            [] => Ok(None),
            [(name, slot)] => Ok(Some(((*name).clone(), (*slot).clone()))),
            many => Err(SlotLookupError::Ambiguous(
                many.iter().map(|(name, _)| (*name).clone()).collect(),
            )),
        }
    }
    fn freeze_slot_command(
        &self,
        _: &NodeRegistration,
        inputs: &Bindings,
        slots: &[CheckedSlot],
    ) -> Result<Bindings, String> {
        if !*self.allow_slot_dispatch.lock().unwrap() {
            return Err("dispatcher cannot honor literal destination".into());
        }
        let [checked] = slots else {
            return Err("unsupported requirements".into());
        };
        let Value::Text(address) = &checked.slot.value else {
            return Err("invalid destination".into());
        };
        let mut frozen = inputs.clone();
        frozen.insert(
            checked.input.clone(),
            Value::EntityRef(EntityId(format!("fixed:{address}"))),
        );
        Ok(frozen)
    }
    fn validate_components(
        &self,
        node: &NodeRegistration,
        inputs: &Bindings,
    ) -> Result<(), String> {
        if node.component_requirements.is_empty()
            || matches!(&inputs["recipient"], Value::EntityRef(entity) if entity.0.starts_with("fixed:") || self.recipient.lock().unwrap().is_some())
        {
            Ok(())
        } else {
            Err("missing Contact".into())
        }
    }
    fn timer_deadline(&self, now_ms: i64, delay: &DurationValue) -> Result<i64, String> {
        now_ms
            .checked_add(delay.amount.as_i64().ok_or("invalid delay")?)
            .ok_or("deadline overflow".into())
    }
    fn freeze_for_approval(
        &self,
        _: &NodeRegistration,
        inputs: &Bindings,
    ) -> Result<Bindings, String> {
        let mut frozen = inputs.clone();
        if frozen.contains_key("recipient") {
            let endpoint = self
                .recipient
                .lock()
                .unwrap()
                .clone()
                .ok_or("recipient cannot be pinned")?;
            frozen.insert("recipient".into(), Value::EntityRef(endpoint));
        }
        Ok(frozen)
    }
}

#[derive(Default)]
pub struct Harness {
    pub journal: Arc<MemoryJournal>,
    pub model: Arc<Model>,
    pub domain: Arc<Domain>,
}

impl Harness {
    pub fn wire(&self, plugins: Vec<PluginRegistration>) -> (Executor, ApprovalIngress) {
        Executor::wire(
            self.journal.clone(),
            self.model.clone(),
            self.domain.clone(),
            plugins,
        )
        .unwrap()
    }
}

pub fn plugin(
    id: &str,
    name: &str,
    inputs: Ports,
    outputs: Ports,
    approval: CapabilityApproval,
) -> PluginRegistration {
    PluginRegistration {
        plugin: id.into(),
        nodes: vec![NodeRegistration {
            key: NodeKey {
                plugin: id.into(),
                name: name.into(),
            },
            inputs,
            outputs,
            approval,
            component_requirements: vec![],
        }],
        events: BTreeMap::new(),
    }
}

pub fn waiting_reply(status: Status) -> ApprovalRequest {
    let Status::AwaitingReply { request } = status else {
        panic!("unexpected status: {status:?}")
    };
    request
}

pub fn pending(status: Status) -> ApprovalRequest {
    let Status::AwaitingApproval(request) = status else {
        panic!("unexpected status: {status:?}")
    };
    request
}

pub fn text(value: &str) -> Value {
    Value::Text(value.into())
}
