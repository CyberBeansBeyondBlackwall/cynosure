use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use cynosure_base_types::{ComponentCatalog, value_matches_type};
use cynosure_contract::{
    ContractFuture,
    approval::CapabilityApproval,
    channel::{NodeOutcome, RunId},
    clock::Clock,
    flow::Flow,
    plugin::{NodeKey, NodeRegistration, PluginRegistration},
    think::{Think, ThinkRequest},
    types::{Bindings, DurationValue, Ports, Type, Value},
};
use cynosure_flow_executor::{ApprovalIngress, Executor, Semantics, Start, Status};
use cynosure_memory_store::{MemoryReader, MemoryStore, register_structure_components};
use cynosure_plugin_channels::{Channels, PluginEndpoint, SqliteJournal, Validator};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    Result, mail,
    triage::{self, Triage},
};

/// The local clock configuration. Fixed time also applies to committed memory events.
#[derive(Clone, Copy, Default)]
pub enum DemoClock {
    #[default]
    System,
    Fixed(i64),
}

impl DemoClock {
    pub fn fixed_rfc3339(value: &str) -> Result<Self> {
        let at = OffsetDateTime::parse(value, &Rfc3339)?;
        Ok(Self::Fixed(
            (at.unix_timestamp_nanos().div_euclid(1_000_000)) as i64,
        ))
    }
}

impl Clock for DemoClock {
    fn now_ms(&self) -> i64 {
        match self {
            Self::System => OffsetDateTime::now_utc()
                .unix_timestamp_nanos()
                .div_euclid(1_000_000) as i64,
            Self::Fixed(ms) => *ms,
        }
    }
}

/// Offline Think adapter for hosts with no configured model.
pub struct NoModel;
impl Think for NoModel {
    fn think(&self, _: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async { Err("no model configured".into()) })
    }
}

/// Trusted local provisioning. The resolver never derives this path from HTTP.
pub struct UserStorage {
    path: PathBuf,
    clock: Arc<dyn Clock>,
}

impl UserStorage {
    pub fn new(path: impl AsRef<Path>, clock: Arc<dyn Clock>) -> Result<Self> {
        let path = std::path::absolute(path)?;
        Ok(Self { path, clock })
    }

    /// Use this for an offline importer to match the serving process's frozen
    /// component catalog and ordinary-flow allowlist. Structure is never flow-writable.
    pub fn open_memory(&self) -> Result<Arc<MemoryStore>> {
        Ok(self.open_memory_with_catalog()?.0)
    }

    fn open_memory_with_catalog(&self) -> Result<(Arc<MemoryStore>, ComponentCatalog)> {
        let mut catalog = ComponentCatalog::starter();
        crate::demo_import::register_components(&mut catalog)?;
        triage::register_component(&mut catalog)?;
        let allowed = catalog.descriptions().map(|d| d.name.clone()).collect();
        register_structure_components(&mut catalog)?;
        let store =
            MemoryStore::open_with_clock(&self.path, catalog.clone(), allowed, self.clock.clone())?;
        Ok((Arc::new(store), catalog))
    }

    pub fn open_channels(&self) -> Result<Channels> {
        Ok(Channels::new(
            Arc::new(SqliteJournal::open(&self.path)?),
            Arc::new(Values),
        ))
    }
}

struct Values;
impl Validator for Values {
    fn validate_value(&self, schema: &Type, value: &Value) -> std::result::Result<(), String> {
        value_matches_type(value, schema)
            .then_some(())
            .ok_or_else(|| "invalid typed value".into())
    }
    fn validate_bindings(
        &self,
        ports: &Ports,
        bindings: &Bindings,
    ) -> std::result::Result<(), String> {
        if ports.len() != bindings.len() {
            return Err("incorrect port count".into());
        }
        for (name, schema) in ports {
            self.validate_value(schema, bindings.get(name).ok_or("missing port")?)?;
        }
        Ok(())
    }
}

struct HostSemantics {
    catalog: ComponentCatalog,
    reader: MemoryReader,
}

impl Semantics for HostSemantics {
    fn validate_flow(
        &self,
        _: &Flow,
        registrations: &BTreeMap<String, PluginRegistration>,
    ) -> std::result::Result<(), String> {
        for node in registrations.values().flat_map(|p| &p.nodes) {
            for req in &node.component_requirements {
                self.catalog
                    .validate_requirement(&node.inputs, req)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }

    fn validate_value(&self, schema: &Type, value: &Value) -> std::result::Result<(), String> {
        value_matches_type(value, schema)
            .then_some(())
            .ok_or_else(|| "invalid typed value".into())
    }

    fn validate_components(
        &self,
        node: &NodeRegistration,
        inputs: &Bindings,
    ) -> std::result::Result<(), String> {
        for req in &node.component_requirements {
            let Some(Value::EntityRef(id)) = inputs.get(&req.input) else {
                return Err("missing entity input".into());
            };
            let entity = self
                .reader
                .entity(id)
                .map_err(|e| e.to_string())?
                .ok_or("unknown entity")?;
            self.catalog
                .check_requirement(req, &entity.components.into_keys().collect())
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn timer_deadline(
        &self,
        now_ms: i64,
        delay: &DurationValue,
    ) -> std::result::Result<i64, String> {
        let scale = match delay.unit.as_str() {
            "milliseconds" => 1,
            "seconds" => 1_000,
            "minutes" => 60_000,
            "hours" => 3_600_000,
            _ => return Err("unsupported timer unit".into()),
        };
        delay
            .amount
            .as_i64()
            .filter(|n| *n >= 0)
            .and_then(|n| n.checked_mul(scale))
            .and_then(|ms| now_ms.checked_add(ms))
            .ok_or_else(|| "invalid timer delay".into())
    }

    fn freeze_for_approval(
        &self,
        node: &NodeRegistration,
        inputs: &Bindings,
    ) -> std::result::Result<Bindings, String> {
        // This registered capability consumes a literal message and nothing else.
        // Future effects need an explicit host freeze policy, not pass-through.
        if node.key == notification_node() {
            return Ok(inputs.clone());
        }
        triage::freeze(&node.key, inputs)
            .ok_or_else(|| "no approval freeze policy or invalid literal delivery inputs".into())
    }
}

pub(crate) fn notification_node() -> NodeKey {
    NodeKey {
        plugin: "web".into(),
        name: "notify".into(),
    }
}

pub struct UserHost {
    pub(crate) memory: Arc<MemoryStore>,
    pub(crate) executor: Executor,
    pub(crate) approvals: ApprovalIngress,
    pub(crate) web: PluginEndpoint,
    pub(crate) journal: Arc<SqliteJournal>,
    triage: Option<Triage>,
    clock: Arc<dyn Clock>,
}

impl UserHost {
    /// Register only trusted plugins and retain their scoped endpoints in the
    /// host composition. Browser requests never supply registrations or flows.
    pub fn open(
        storage: &UserStorage,
        think: Arc<dyn Think>,
        register: impl FnOnce(&mut Channels) -> Result<()>,
    ) -> Result<Arc<Self>> {
        Self::open_with_think(storage, |_| Ok(think), register)
    }

    /// Build a Think adapter with the same user-scoped reader used by the host.
    pub fn open_with_think(
        storage: &UserStorage,
        build_think: impl FnOnce(MemoryReader) -> Result<Arc<dyn Think>>,
        register: impl FnOnce(&mut Channels) -> Result<()>,
    ) -> Result<Arc<Self>> {
        Self::assemble(storage, build_think, register, false)
    }

    pub fn open_triage(
        storage: &UserStorage,
        build_think: impl FnOnce(MemoryReader) -> Result<Arc<dyn Think>>,
    ) -> Result<Arc<Self>> {
        Self::assemble(storage, build_think, |_| Ok(()), true)
    }

    fn assemble(
        storage: &UserStorage,
        build_think: impl FnOnce(MemoryReader) -> Result<Arc<dyn Think>>,
        register: impl FnOnce(&mut Channels) -> Result<()>,
        enable_triage: bool,
    ) -> Result<Arc<Self>> {
        let (memory, catalog) = storage.open_memory_with_catalog()?;
        let reader = memory.reader();
        let think = build_think(reader.clone())?;
        let mut channels = storage.open_channels()?;
        let web = channels.register(
            PluginRegistration {
                plugin: "web".into(),
                nodes: vec![NodeRegistration {
                    key: notification_node(),
                    inputs: [("message".into(), Type::Text)].into(),
                    outputs: BTreeMap::new(),
                    component_requirements: vec![],
                    approval: CapabilityApproval::NotRequired,
                }],
                events: BTreeMap::new(),
            },
            "web/dispatch",
        )?;
        register(&mut channels)?;
        let triage = enable_triage
            .then(|| Triage::register(&mut channels))
            .transpose()?;
        let journal = Arc::new(SqliteJournal::open(&storage.path)?);
        let (executor, approvals) = Executor::wire(
            journal.clone(),
            think,
            Arc::new(HostSemantics { catalog, reader }),
            channels.registrations().cloned(),
        )?;
        let executor = executor.with_memory_writer(Arc::new(memory.flow_writer()?));
        Ok(Arc::new(Self {
            memory,
            executor,
            approvals,
            web,
            journal,
            triage,
            clock: storage.clock.clone(),
        }))
    }

    pub async fn start(&self, run: RunId, flow: Flow, start: Start) -> Result<Status> {
        Ok(self.executor.start(run, flow, start).await?)
    }

    pub async fn status(&self, run: &RunId) -> Result<Status> {
        Ok(self.executor.status(run).await?)
    }

    /// Read the next event's ID and start from the same durable trigger cursor.
    /// Only one driver per database; the executor advances the cursor in the
    /// same transaction that creates the run. The run ID includes the sequence
    /// so replay or resume cannot create duplicates.
    pub(crate) async fn next_mail(&self) -> Result<Option<(RunId, String)>> {
        use cynosure_contract::{
            channel::{Direction, Payload, StreamKey},
            journal::{CursorKey, Journal},
        };
        let stream = StreamKey {
            plugin: mail::PLUGIN.into(),
            direction: Direction::Inbound,
        };
        let cursor = self
            .journal
            .cursor(CursorKey {
                reader: triage::READER.into(),
                stream: stream.clone(),
            })
            .await?;
        let Some(envelope) = self.journal.read_after(stream, cursor, 1).await?.pop() else {
            return Ok(None);
        };
        let Payload::Event {
            event,
            run: None,
            value: Value::Record(fields),
        } = envelope.payload
        else {
            return Err("not an inbound mail event".into());
        };
        let Some(Value::Text(id)) = fields.get("id").filter(|_| event == mail::RECEIVED) else {
            return Err("missing inbound mail ID".into());
        };
        let run = RunId(format!("{}:{}", triage::READER, envelope.sequence));
        self.start(
            run.clone(),
            triage::flow(),
            Start::PluginEvent {
                reader: triage::READER.into(),
            },
        )
        .await?;
        Ok(Some((run, id.clone())))
    }

    pub(crate) async fn dispatch_triage(&self) -> Result<()> {
        if let Some(triage) = &self.triage {
            triage
                .dispatch(&self.memory.reader(), &self.journal)
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn poll_run(
        &self,
        run: &RunId,
    ) -> cynosure_flow_executor::Result<cynosure_flow_executor::Step> {
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(self.executor.poll(run, self.clock.now_ms()))
        })
    }

    /// Drive checkpoints (including recovered runs) and the ordinary web
    /// endpoint. Run once per served user, owned by the serving process.
    pub async fn drive(&self) {
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            if self.triage.is_some() && self.next_mail().await.is_err() {
                eprintln!("could not start the next inbound mail run");
            }
            match self.executor.runs().await {
                Ok(runs) => {
                    for run in runs {
                        // Semantics hooks can do blocking memory reads. Keep them
                        // off the HTTP runtime worker lanes.
                        if let Err(err) = self.poll_run(&run).await {
                            if self.triage.is_some() && run.0.starts_with(triage::READER) {
                                eprintln!("mail triage run poll failed: {}", run.0);
                            } else {
                                eprintln!("poll {}: {err}", run.0);
                            }
                        }
                    }
                }
                Err(err) => eprintln!("list runs: {err}"),
            }
            if self.dispatch_triage().await.is_err() {
                eprintln!("local triage dispatch failed");
            }
            if let Err(err) = self.dispatch_web().await {
                eprintln!("web dispatch: {err}");
            }
        }
    }

    async fn dispatch_web(&self) -> Result<()> {
        let mut cursor = self.web.cursor().await?;
        for command in self.web.read_after(cursor, 128).await? {
            // The committed command is itself the browser notification.
            // No external side effect to repeat if a reply is replayed.
            self.web
                .reply(
                    &command,
                    NodeOutcome::Succeeded {
                        outputs: Bindings::new(),
                    },
                )
                .await?;
            if !self.web.acknowledge(cursor, command.sequence()).await? {
                break;
            }
            cursor = command.sequence();
        }
        Ok(())
    }
}
