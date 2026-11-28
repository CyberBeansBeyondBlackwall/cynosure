mod activity;
mod mail_decisions;
mod mail_drain;
pub use mail_decisions::{
    AttachMailRepeat, MailDecisionEvidence, MailDecisionOrigin, MailDecisionRef,
};
pub use mail_drain::{MailDrainError, MailDrainKind, MailDrainStage};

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
    slot::{Slot, SlotName, SlotSelector, SlotTypeId},
    think::{Think, ThinkRequest},
    types::{Bindings, DurationValue, EntityId, Ports, Type, Value},
};
use cynosure_flow_executor::{
    ApprovalIngress, Executor, Semantics, SlotLookupError, Start, Status,
};
use cynosure_memory_store::{MemoryReader, MemoryStore, SlotLookup, register_structure_components};
use cynosure_plugin_channels::{Channels, PluginEndpoint, SqliteJournal, Validator};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    Result, calendar_reschedule, mail,
    manager::{self, Policy},
    morning_digest, scheduler,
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
    pub(crate) path: PathBuf,
    profile: Option<ProfileBinding>,
    pub(crate) clock: Arc<dyn Clock>,
    scheduler: Option<scheduler::Config>,
    todo_cap: u32,
    missed_action_grace_ms: i64,
    pub(crate) todo_waiting: Option<crate::assignment_followup::Scope>,
    calendar_reschedule: bool,
    timed_notice_fixture: bool,
    pub(crate) authored_workflows: Option<crate::authored_workflows::AuthoredWorkflows>,
    pub(crate) demo_starters: bool,
    meeting_worker: Option<crate::meeting_protocol::WorkerConfig>,
    demo_replay: bool,
    morning_model: Option<Arc<dyn Think>>,
    morning_research: Option<Arc<dyn cynosure_llm_client::ModelStep>>,
    chat_time_zone: Option<chrono_tz::Tz>,
    #[cfg(unix)]
    pub(crate) preference_repo: Option<Arc<crate::workflow_repo::WorkflowRepo>>,
}

struct ProfileBinding {
    instructions: String,
    policy: Policy,
    fingerprint: String,
}

impl UserStorage {
    pub fn new(path: impl AsRef<Path>, clock: Arc<dyn Clock>) -> Result<Self> {
        let path = std::path::absolute(path)?;
        let missed_action_grace_seconds =
            match std::env::var("CYNOSURE_MISSED_ACTION_GRACE_SECONDS") {
                Ok(value) => value.parse::<u32>().map_err(
                    |_| "CYNOSURE_MISSED_ACTION_GRACE_SECONDS must be a nonnegative integer",
                )?,
                Err(std::env::VarError::NotPresent) => 120,
                Err(err) => return Err(err.into()),
            };
        Ok(Self {
            path,
            profile: None,
            clock,
            scheduler: None,
            todo_cap: crate::todo::DEFAULT_CAP,
            missed_action_grace_ms: i64::from(missed_action_grace_seconds) * 1000,
            todo_waiting: None,
            calendar_reschedule: false,
            timed_notice_fixture: false,
            authored_workflows: None,
            demo_starters: false,
            meeting_worker: None,
            demo_replay: false,
            morning_model: None,
            morning_research: None,
            chat_time_zone: None,
            #[cfg(unix)]
            preference_repo: None,
        })
    }

    pub(crate) fn profiled(
        path: PathBuf,
        clock: Arc<dyn Clock>,
        instructions: String,
        policy: Policy,
        fingerprint: String,
    ) -> Result<Self> {
        let mut storage = Self::new(path, clock)?;
        storage.profile = Some(ProfileBinding {
            instructions,
            policy,
            fingerprint,
        });
        Ok(storage)
    }

    pub(crate) fn with_regular_day_clock(mut self, wall: Arc<dyn Clock>) -> Result<Self> {
        self.check_binding()?;
        self.clock = crate::demo_clock::regular_day(&self.path, wall)?;
        Ok(self)
    }

    pub(crate) fn instructions(&self) -> Option<&str> {
        self.profile.as_ref().map(|p| p.instructions.as_str())
    }

    /// Read meeting launcher settings for the primary operator's host.
    pub fn with_meeting_worker_from_env(mut self) -> Result<Self> {
        self.meeting_worker = crate::meeting_protocol::WorkerConfig::from_env(&self.path)?;
        Ok(self)
    }

    pub(crate) fn with_remote_meeting_copy(
        mut self,
        queue: &Path,
        zone: chrono_tz::Tz,
        copy_id: &str,
    ) -> Result<Self> {
        self.meeting_worker = Some(crate::meeting_protocol::WorkerConfig::remote_copy(
            &self.path, zone, queue, copy_id,
        )?);
        Ok(self)
    }

    fn check_binding(&self) -> Result<Option<String>> {
        manager::check_database(
            &self.path,
            self.profile.as_ref().map(|p| p.fingerprint.as_str()),
        )
    }

    /// Opt in to authored workflows with trusted version and review adapters.
    pub fn with_authored_workflows(
        mut self,
        config: crate::authored_workflows::AuthoredWorkflows,
    ) -> Self {
        self.authored_workflows = Some(config);
        self
    }

    /// The model for the morning summary step, from trusted configuration.
    /// Without it the step uses the host's model.
    pub fn with_morning_model(mut self, model: Arc<dyn Think>) -> Self {
        self.morning_model = Some(model);
        self
    }

    pub fn with_chat_time_zone(mut self, zone: chrono_tz::Tz) -> Self {
        self.chat_time_zone = Some(zone);
        self
    }

    /// The model for the morning step's research turns, which read memory
    /// with tools. Without it research is one tool-less call of the morning
    /// model, which suits only stubs and offline previews.
    pub fn with_morning_research(mut self, model: Arc<dyn cynosure_llm_client::ModelStep>) -> Self {
        self.morning_research = Some(model);
        self
    }

    pub(crate) fn with_demo_replay(mut self) -> Self {
        self.demo_replay = true;
        self
    }

    pub fn with_todo_cap(mut self, cap: u32) -> Self {
        self.todo_cap = cap;
        self
    }

    /// Install the scheduler for this user without creating any schedules.
    pub fn with_scheduler(mut self, config: scheduler::Config) -> Self {
        self.scheduler = Some(config);
        self
    }

    /// Install the local archive-only calendar flow and calendar ask renderer.
    #[doc(hidden)]
    pub fn with_timed_notice_fixture(mut self) -> Self {
        self.timed_notice_fixture = true;
        self
    }

    pub fn with_calendar_reschedule(mut self) -> Self {
        self.calendar_reschedule = true;
        self
    }

    /// Use this for an offline importer to match the serving process's frozen
    /// component catalog and ordinary-flow allowlist. Structure is never flow-writable.
    pub fn open_memory(&self) -> Result<Arc<MemoryStore>> {
        Ok(self.open_memory_with_catalog()?.0)
    }

    fn open_memory_with_catalog(&self) -> Result<(Arc<MemoryStore>, ComponentCatalog)> {
        self.check_binding()?;
        let mut catalog = ComponentCatalog::starter();
        crate::demo_import::register_components(&mut catalog)?;
        triage::register_component(&mut catalog)?;
        crate::meeting_protocol::register_component(&mut catalog)?;
        let allowed = catalog.descriptions().map(|d| d.name.clone()).collect();
        crate::web::entity_profile::register_components(&mut catalog)?;
        register_structure_components(&mut catalog)?;
        let store = MemoryStore::open_with_added_component(
            &self.path,
            catalog.clone(),
            allowed,
            self.clock.clone(),
            crate::web::entity_profile::MEETING_TRANSCRIPT,
        )?;
        let store = if self.demo_replay {
            store.with_reservation_ids(|namespace, key| {
                let id = crate::demo_starters::stable_id(&format!("entity/{namespace}"), key);
                EntityId(id.to_string())
            })
        } else {
            store
        };
        if let Some(instructions) = self.instructions() {
            store.put_source(crate::demo_import::PROFILE_SOURCE, instructions)?;
        }
        Ok((Arc::new(store), catalog))
    }

    pub fn open_channels(&self) -> Result<Channels> {
        self.check_binding()?;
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
        _: &BTreeMap<String, PluginRegistration>,
    ) -> std::result::Result<(), String> {
        Ok(())
    }

    fn validate_value(&self, schema: &Type, value: &Value) -> std::result::Result<(), String> {
        value_matches_type(value, schema)
            .then_some(())
            .ok_or_else(|| "invalid typed value".into())
    }

    fn slot_schema(&self, id: &SlotTypeId) -> std::result::Result<Type, SlotLookupError> {
        self.catalog
            .slot_schema(id)
            .map_err(|e| SlotLookupError::Invalid(e.to_string()))
    }

    fn resolve_slot(
        &self,
        entity: &EntityId,
        selector: &SlotSelector,
    ) -> std::result::Result<Option<(SlotName, Slot)>, SlotLookupError> {
        match self
            .reader
            .lookup_slot(entity, selector)
            .map_err(|e| SlotLookupError::Invalid(e.to_string()))?
        {
            SlotLookup::Missing => Ok(None),
            SlotLookup::Unique { name, entry } => Ok(Some((name, entry.slot))),
            SlotLookup::Ambiguous(names) => Err(SlotLookupError::Ambiguous(names)),
        }
    }

    // Slot-backed commands deliberately use Semantics' rejecting freeze default:
    // none of the installed dispatchers consumes frozen slot requirements.

    fn timer_deadline(
        &self,
        now_ms: i64,
        delay: &DurationValue,
    ) -> std::result::Result<i64, String> {
        cynosure_base_types::timer_delay_ms(delay)?
            .checked_add(now_ms)
            .ok_or_else(|| "timer deadline overflow".into())
    }

    fn freeze_for_approval(
        &self,
        node: &NodeRegistration,
        inputs: &Bindings,
    ) -> std::result::Result<Bindings, String> {
        // This registered capability consumes a literal message and nothing else.
        // Future effects need an explicit host freeze policy, not pass-through.
        if is_local_notice(&node.key) {
            return Ok(inputs.clone());
        }
        crate::meeting_protocol::freeze(&node.key, inputs)
            .or_else(|| triage::freeze(&node.key, inputs))
            .ok_or_else(|| "no approval freeze policy or invalid literal delivery inputs".into())
    }
}

pub(crate) fn notification_node() -> NodeKey {
    NodeKey {
        plugin: "web".into(),
        name: "notify".into(),
    }
}

pub(crate) const TIMED_NOTICE: &str = "fixture_timed_notice";

pub(crate) fn is_local_notice(key: &NodeKey) -> bool {
    key.plugin == "web" && matches!(key.name.as_str(), "notify" | TIMED_NOTICE)
}

pub struct UserHost {
    #[cfg(unix)]
    preference_repo: Option<Arc<crate::workflow_repo::WorkflowRepo>>,
    pub(crate) authored_workflows: Option<crate::authored_workflows::Installed>,
    pub(crate) demo_replay: bool,
    pub(crate) demo_starters: Option<crate::demo_starters::Installed>,
    pub chat: crate::chat::ChatStore,
    pub(crate) activity: Arc<activity::Activity>,
    pub(crate) todo: crate::todo::Store,
    pub(crate) todo_waiting: Option<crate::assignment_followup::Scope>,
    chat_think: Arc<dyn Think>,
    chat_replies: tokio::sync::Mutex<()>,
    pub(crate) web_actions: tokio::sync::Mutex<()>,
    pub(crate) chat_sync: tokio::sync::Mutex<()>,
    pub(crate) memory: Arc<MemoryStore>,
    pub(crate) executor: Executor,
    pub(crate) approvals: ApprovalIngress,
    pub(crate) web: PluginEndpoint,
    pub(crate) journal: Arc<SqliteJournal>,
    triage: Option<Triage>,
    pub(crate) mail_run_prefix: String,
    pub(crate) ingestion: Option<triage::ingest::Ingestion>,
    pub(crate) meeting_protocol: Option<crate::meeting_protocol::Installed>,
    scheduler: Option<scheduler::Installed>,
    pub(crate) calendar: Option<calendar_reschedule::Installed>,
    digest: Option<morning_digest::Installed>,
    pub(crate) compose: Arc<morning_digest::ComposeState>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) chat_time_zone: chrono_tz::Tz,
    pub(crate) missed_action_grace_ms: i64,
    _replay_lock: Option<Arc<std::fs::File>>,
}

type IngestionModel = Arc<dyn cynosure_llm_client::ModelStep>;

struct IngestionConfig<'a> {
    model: IngestionModel,
    max_steps: u32,
    intake: Option<&'a crate::demo_import::ReplayIntake>,
    diagnose_repeat_visibility: bool,
}

impl UserHost {
    #[cfg(unix)]
    pub(crate) fn preference_repo(&self) -> Option<&crate::workflow_repo::WorkflowRepo> {
        self.preference_repo.as_deref()
    }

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
        Self::assemble(storage, build_think, register, false, None, None)
    }

    pub fn open_triage(
        storage: &UserStorage,
        build_think: impl FnOnce(MemoryReader) -> Result<Arc<dyn Think>>,
    ) -> Result<Arc<Self>> {
        Self::assemble(storage, build_think, |_| Ok(()), true, None, None)
    }

    /// Opt in to observed per-letter research in the normal mail executor.
    pub fn open_ingestion(
        storage: &UserStorage,
        model: Arc<dyn cynosure_llm_client::ModelStep>,
        max_steps: u32,
    ) -> Result<Arc<Self>> {
        Self::open_ingestion_with_think(storage, model, max_steps, |_| Ok(Arc::new(NoModel)))
    }

    pub(crate) fn open_ingestion_with_think(
        storage: &UserStorage,
        model: IngestionModel,
        max_steps: u32,
        build_think: impl FnOnce(MemoryReader) -> Result<Arc<dyn Think>>,
    ) -> Result<Arc<Self>> {
        Self::open_ingestion_config(
            storage,
            IngestionConfig {
                model,
                max_steps,
                intake: None,
                diagnose_repeat_visibility: false,
            },
            build_think,
        )
    }

    pub(crate) fn open_jury_demo(
        storage: &UserStorage,
        model: IngestionModel,
        build_think: impl FnOnce(MemoryReader) -> Result<Arc<dyn Think>>,
        max_steps: u32,
    ) -> Result<Arc<Self>> {
        Self::assemble(
            storage,
            build_think,
            |_| Ok(()),
            true,
            Some(crate::meeting_protocol::Options { worker: None }),
            Some(IngestionConfig {
                model,
                max_steps,
                intake: None,
                diagnose_repeat_visibility: false,
            }),
        )
    }

    pub(crate) fn open_ingestion_with_meetings(
        storage: &UserStorage,
        model: IngestionModel,
        build_think: impl FnOnce(MemoryReader) -> Result<Arc<dyn Think>>,
        worker: crate::meeting_protocol::WorkerConfig,
    ) -> Result<Arc<Self>> {
        Self::assemble(
            storage,
            |reader| {
                Ok(crate::meeting_protocol::ground_meeting_steps(build_think(
                    reader,
                )?))
            },
            |_| Ok(()),
            true,
            Some(crate::meeting_protocol::Options {
                worker: Some(worker),
            }),
            Some(IngestionConfig {
                model,
                max_steps: 1,
                intake: None,
                diagnose_repeat_visibility: false,
            }),
        )
    }

    pub(crate) fn open_replay_ingestion(
        storage: &UserStorage,
        model: IngestionModel,
        max_steps: u32,
        intake: &crate::demo_import::ReplayIntake,
        diagnose_repeat_visibility: bool,
    ) -> Result<Arc<Self>> {
        Self::open_ingestion_config(
            storage,
            IngestionConfig {
                model,
                max_steps,
                intake: Some(intake),
                diagnose_repeat_visibility,
            },
            |_| Ok(Arc::new(NoModel)),
        )
    }

    fn open_ingestion_config(
        storage: &UserStorage,
        config: IngestionConfig<'_>,
        build_think: impl FnOnce(MemoryReader) -> Result<Arc<dyn Think>>,
    ) -> Result<Arc<Self>> {
        Self::assemble(storage, build_think, |_| Ok(()), true, None, Some(config))
    }

    pub(crate) fn open_meeting_protocol(
        storage: &UserStorage,
        think: Arc<dyn Think>,
        options: crate::meeting_protocol::Options,
    ) -> Result<Arc<Self>> {
        Self::assemble(
            storage,
            |_| Ok(think),
            |_| Ok(()),
            false,
            Some(options),
            None,
        )
    }

    pub(crate) fn open_shoot(
        storage: &UserStorage,
        settled_mail: IngestionModel,
        model: Arc<dyn Think>,
    ) -> Result<Arc<Self>> {
        Self::assemble(
            storage,
            |_| Ok(crate::meeting_protocol::ground_meeting_steps(model)),
            |_| Ok(()),
            true,
            Some(crate::meeting_protocol::Options { worker: None }),
            Some(IngestionConfig {
                model: settled_mail,
                max_steps: 1,
                intake: None,
                diagnose_repeat_visibility: false,
            }),
        )
    }

    fn assemble(
        storage: &UserStorage,
        build_think: impl FnOnce(MemoryReader) -> Result<Arc<dyn Think>>,
        register: impl FnOnce(&mut Channels) -> Result<()>,
        enable_triage: bool,
        install_meeting: Option<crate::meeting_protocol::Options>,
        ingestion: Option<IngestionConfig<'_>>,
    ) -> Result<Arc<Self>> {
        let replay_lock = if let Some(intake) = ingestion.as_ref().and_then(|config| config.intake)
        {
            Some(intake.lock_for(storage)?)
        } else if triage::replay::is_replay_db(&storage.path)? {
            let (lock, db) = crate::demo_import::import_lock(storage)?;
            if triage::replay::pending_recovery(&db)? {
                return Err(
                    "replay has a reserved mail retry; use the exact frontier retry command".into(),
                );
            }
            Some(Arc::new(lock))
        } else {
            None
        };
        let instance = storage.check_binding()?;
        let mail_run_prefix = match instance {
            Some(instance) => format!("{}:{instance}", triage::READER),
            None => triage::READER.to_owned(),
        };
        let (memory, catalog) = storage.open_memory_with_catalog()?;
        let reader = memory.reader();
        let think = build_think(reader.clone())?;
        let workflow_agent = think.clone();
        let think = if install_meeting.is_none() && storage.meeting_worker.is_some() {
            crate::meeting_protocol::ground_meeting_steps(think)
        } else {
            think
        };
        #[cfg(unix)]
        let think = match &storage.preference_repo {
            Some(repo) => {
                Arc::new(crate::preferences::Context(repo.clone(), think)) as Arc<dyn Think>
            }
            None => think,
        };
        let mut channels = storage.open_channels()?;
        let digest_zone = storage
            .scheduler
            .as_ref()
            .and_then(|config| config.bound_time_zone(morning_digest::EVENT))
            .or_else(|| storage.demo_starters.then_some(chrono_tz::Europe::Moscow));
        let web = channels.register(
            PluginRegistration {
                plugin: "web".into(),
                nodes: vec![
                    NodeRegistration {
                        key: notification_node(),
                        inputs: [("message".into(), Type::Text)].into(),
                        outputs: BTreeMap::new(),
                        slot_requirements: vec![],
                        approval: CapabilityApproval::NotRequired,
                    },
                    crate::web_ask::registration(),
                    crate::assignment_followup::reminder_ask_registration(),
                    crate::chat::show_registration(),
                    crate::chat::mail_notice::registration(),
                ]
                .into_iter()
                .chain(
                    storage
                        .calendar_reschedule
                        .then(calendar_reschedule::ask_registration),
                )
                .chain(storage.timed_notice_fixture.then(|| {
                    NodeRegistration {
                        key: NodeKey {
                            plugin: "web".into(),
                            name: TIMED_NOTICE.into(),
                        },
                        inputs: [
                            ("message".into(), Type::Text),
                            ("respond_by".into(), Type::Time),
                        ]
                        .into(),
                        outputs: BTreeMap::new(),
                        slot_requirements: vec![],
                        approval: CapabilityApproval::Required,
                    }
                }))
                .chain(storage.scheduler.as_ref().map(|_| NodeRegistration {
                    key: crate::authored_workflows::mail_report::node(),
                    inputs: BTreeMap::new(),
                    outputs: [("message".into(), Type::Text)].into(),
                    slot_requirements: vec![],
                    approval: CapabilityApproval::NotRequired,
                }))
                .chain(digest_zone.map(|_| morning_digest::widget_registration()))
                .collect(),
                events: BTreeMap::new(),
            },
            "web/dispatch",
        )?;
        register(&mut channels)?;
        let install_meeting = match (&storage.meeting_worker, install_meeting) {
            (Some(worker), None | Some(crate::meeting_protocol::Options { worker: None })) => {
                Some(crate::meeting_protocol::Options {
                    worker: Some(worker.clone()),
                })
            }
            (_, options) => options,
        };
        let meeting_protocol = install_meeting
            .map(|options| {
                crate::meeting_protocol::Installed::register(&mut channels, &storage.path, options)
            })
            .transpose()?;
        let triage = enable_triage
            .then(|| {
                Triage::register(
                    &mut channels,
                    storage.profile.as_ref().map(|p| p.policy.clone()),
                    mail_run_prefix.clone(),
                )
            })
            .transpose()?;
        let ingestion = ingestion
            .map(
                |IngestionConfig {
                     model,
                     max_steps,
                     diagnose_repeat_visibility,
                     ..
                 }| {
                    triage::ingest::Ingestion::open(
                        &mut channels,
                        &storage.path,
                        model,
                        reader.clone(),
                        max_steps,
                        diagnose_repeat_visibility,
                    )
                },
            )
            .transpose()?;
        let digest = digest_zone
            .map(|zone| morning_digest::Installed::register(zone, &mut channels))
            .transpose()?;
        let scheduler = storage
            .scheduler
            .as_ref()
            .map(|config| scheduler::Installed::register(config, &storage.path, &mut channels))
            .transpose()?;
        let calendar = storage
            .calendar_reschedule
            .then(|| calendar_reschedule::Installed::register(&storage.path, &mut channels))
            .transpose()?;
        let journal = Arc::new(SqliteJournal::open(&storage.path)?);
        let demo_starters = storage
            .demo_starters
            .then(|| crate::demo_starters::Installed::register(&storage.path, &mut channels))
            .transpose()?;
        let authored_workflows =
            storage
                .authored_workflows
                .clone()
                .map(|config| crate::authored_workflows::Installed {
                    config,
                    plugins: channels
                        .registrations()
                        .map(|p| (p.plugin.clone(), p.clone()))
                        .collect(),
                    components: catalog.clone(),
                    scheduler_zone: storage.scheduler.as_ref().map(scheduler::Config::time_zone),
                    transition: Default::default(),
                });
        let compose = Arc::new(morning_digest::ComposeState::open(
            &storage.path,
            storage.clock.clone(),
        )?);
        let activity = Arc::new(activity::Activity::default());
        let executor_think: Arc<dyn Think> = if triage.is_some() && ingestion.is_none() {
            Arc::new(activity::MailThink {
                inner: think.clone(),
                activity: activity.clone(),
                run_prefix: mail_run_prefix.clone(),
            })
        } else {
            think.clone()
        };
        let steps: Arc<dyn Think> = Arc::new(crate::mail_rule::Steps(executor_think));
        let morning_model = storage.morning_model.clone().unwrap_or(steps.clone());
        let (executor, approvals) = Executor::wire(
            journal.clone(),
            Arc::new(morning_digest::Compose {
                inner: steps.clone(),
                research: storage.morning_research.clone().unwrap_or_else(|| {
                    Arc::new(morning_digest::investigate::ThinkStep(
                        morning_model.clone(),
                    ))
                }),
                model: morning_model,
                memory: memory.clone(),
                state: compose.clone(),
            }),
            Arc::new(HostSemantics { catalog, reader }),
            channels.registrations().cloned(),
        )?;
        let executor = executor
            .with_agent(workflow_agent)
            .with_slot_writer(Arc::new(memory.slot_writer()?));
        if let Some(scheduler) = &scheduler {
            scheduler.validate(&executor)?;
        }
        let chat = crate::chat::ChatStore::open_with_ids(&storage.path, storage.demo_replay)?;
        if authored_workflows.is_some() {
            chat.install_authored_event_guard()?;
        }
        let host = Arc::new(Self {
            #[cfg(unix)]
            preference_repo: storage.preference_repo.clone(),
            authored_workflows,
            demo_starters,
            demo_replay: storage.demo_replay,
            chat,
            todo: crate::todo::Store::open(&storage.path, storage.todo_cap)?,
            todo_waiting: storage.todo_waiting.clone(),
            missed_action_grace_ms: storage.missed_action_grace_ms,
            chat_think: think,
            chat_replies: Default::default(),
            web_actions: Default::default(),
            chat_sync: Default::default(),
            activity,
            memory,
            executor,
            approvals,
            web,
            journal,
            triage,
            ingestion,
            mail_run_prefix,
            meeting_protocol,
            scheduler,
            calendar,
            digest,
            compose,
            clock: storage.clock.clone(),
            chat_time_zone: storage
                .chat_time_zone
                .or(digest_zone)
                .or_else(|| storage.scheduler.as_ref().map(scheduler::Config::time_zone))
                .unwrap_or(chrono_tz::UTC),
            _replay_lock: replay_lock,
        });
        if storage.demo_starters {
            crate::demo_starters::seed(&host, &storage.path)?;
        }
        Ok(host)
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
        let run = RunId(format!("{}:{}", self.mail_run_prefix, envelope.sequence));
        self.start(
            run.clone(),
            if self.ingestion.is_some() {
                triage::ingest::flow()
            } else {
                triage::configured_flow(self.triage.as_ref().is_some_and(Triage::profiled))
            },
            Start::PluginEvent {
                reader: triage::READER.into(),
            },
        )
        .await?;
        Ok(Some((run, id.clone())))
    }

    pub(crate) async fn dispatch_mail_retry(&self, run: &RunId) -> Result<()> {
        self.triage
            .as_ref()
            .ok_or("mail planner not installed")?
            .dispatch_scoped(&self.memory, &self.journal, Some(run))
            .await
    }

    pub(crate) async fn dispatch_triage(&self) -> Result<()> {
        if let Some(triage) = &self.triage {
            triage.dispatch(&self.memory, &self.journal).await?;
        }
        if let Some(ingestion) = &self.ingestion {
            ingestion.dispatch(self).await?;
        }
        if let Some(starters) = &self.demo_starters {
            starters.dispatch(self).await?;
        }
        Ok(())
    }

    pub(crate) fn is_mail_run(&self, run: &RunId) -> bool {
        activity::is_mail_run(&self.mail_run_prefix, run)
    }

    // A decision at a human hold does not stop later mail. A still-running
    // intake does: later research must see the completed earlier decisions.
    async fn active_mail(&self, strict: bool) -> Result<Vec<RunId>> {
        let retry = self.chat.settled_retry()?;
        let mut active = vec![];
        for run in
            self.executor.runs().await?.into_iter().filter(|r| {
                self.is_mail_run(r) || retry.as_ref().is_some_and(|(_, run, _)| r == run)
            })
        {
            match self.status(&run).await? {
                Status::AwaitingApproval(_) => {
                    // Consume a real answer, if one was already recorded.
                    if self.poll_run(&run).await?.progressed {
                        active.push(run);
                    }
                }
                Status::ApprovalGrace { due_ms, .. } if due_ms > self.clock.now_ms() => (),
                Status::Completed { .. } | Status::Denied => (),
                Status::Failed { .. }
                    if retry
                        .as_ref()
                        .is_some_and(|(original, _, _)| original == &run) => {}
                Status::Failed { .. } if strict => return Err(mail_drain::TerminalMailRun.into()),
                Status::Failed { .. } => (),
                _ => active.push(run),
            }
        }
        Ok(active)
    }

    pub(crate) async fn poll_run(
        &self,
        run: &RunId,
    ) -> cynosure_flow_executor::Result<cynosure_flow_executor::Step> {
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(self.executor.poll(run, self.clock.now_ms()))
        })
    }

    pub(crate) async fn poll_run_batched(
        &self,
        run: &RunId,
    ) -> cynosure_flow_executor::Result<cynosure_flow_executor::Step> {
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(
                self.executor
                    .poll_with_reply_batch(run, self.clock.now_ms()),
            )
        })
    }

    pub(crate) async fn work_schedule(
        &self,
        zone: chrono_tz::Tz,
        date: chrono::NaiveDate,
    ) -> Result<Vec<scheduler::Occurrence>> {
        let mut rows = match &self.scheduler {
            Some(scheduler) => {
                scheduler
                    .work_schedule(self.journal.as_ref(), zone, date)
                    .await?
            }
            None => vec![],
        };
        rows.extend(self.authored_work_schedule(zone, date)?);
        rows.sort_by_key(|run| run.at);
        Ok(rows)
    }

    pub(crate) async fn tick_scheduler(&self) -> Result<()> {
        if let Some(scheduler) = &self.scheduler {
            scheduler
                .tick(&self.executor, self.journal.as_ref(), self.clock.now_ms())
                .await?;
            if let Some(zone) = scheduler.event_time_zone(crate::todo::MONDAY) {
                self.todo.tick(self.journal.as_ref(), zone).await?;
            }
        }
        Ok(())
    }

    /// Drive checkpoints (including recovered runs) and the ordinary web
    /// endpoint. Run once per served user, owned by the serving process.
    pub async fn drive(&self) {
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            self.drive_once().await;
            if let Err(err) = crate::chat::sync(self).await {
                eprintln!("chat projection: {err}");
            }
        }
    }

    async fn drive_run(&self, run: &RunId) -> Result<()> {
        let step = self.poll_run(run).await?;
        if let Status::AwaitingApproval(request) = step.status
            && request.node == crate::meeting_protocol::join_node()
            && self
                .scheduled_meeting(run)?
                .is_some_and(|meeting| meeting.inputs == request.inputs)
        {
            crate::meeting_protocol::approve_join(self, &request).await?;
        }
        Ok(())
    }

    // The local preview can stage producers before standalone chat reconciliation.
    pub(crate) async fn drive_once(&self) {
        if let Err(err) = crate::assignment_followup::flush_automation(self).await {
            eprintln!("local automation receipt projection failed: {err}");
        } else if let Err(err) = self.tick_scheduler().await {
            eprintln!("scheduler: {err}");
        }
        if let Err(err) = self.dispatch_authored_schedules().await {
            eprintln!("authored schedule: {err}");
        }
        if let Err(err) = self.dispatch_authored_events().await {
            eprintln!("authored trigger: {err}");
        }
        if self.triage.is_some() {
            let ready = if self.ingestion.is_some() {
                self.active_mail(false).await.map(|runs| runs.is_empty())
            } else {
                Ok(true)
            };
            match ready {
                Ok(true) if self.next_mail().await.is_err() => {
                    eprintln!("could not start the next inbound mail run")
                }
                Err(_) => eprintln!("could not inspect inbound mail checkpoints"),
                _ => (),
            }
        }
        if let Some(meeting) = &self.meeting_protocol
            && meeting.start_next(self).await.is_err()
        {
            eprintln!("meeting protocol trigger failed");
        }
        match self.executor.runs().await {
            Ok(runs) => {
                for run in runs {
                    // A morning summary that failed waits for its backoff.
                    if self.compose.waiting(&run) {
                        continue;
                    }
                    // Semantics hooks can do blocking memory reads. Keep them
                    // off the HTTP runtime worker lanes.
                    if let Err(err) = self.drive_run(&run).await {
                        if run.0.starts_with(triage::READER)
                            || run.0.starts_with("meeting-protocol/")
                        {
                            eprintln!("local run poll failed: {}", run.0);
                        } else {
                            eprintln!("poll {}: {err}", run.0);
                        }
                    }
                }
            }
            Err(err) => eprintln!("list runs: {err}"),
        }
        if let Err(err) = morning_digest::announce_delays(self) {
            eprintln!("morning delay notice: {err}");
        }
        if self.dispatch_triage().await.is_err() {
            eprintln!("local triage dispatch failed");
        }
        if let Some(calendar) = &self.calendar
            && calendar.dispatch(self).await.is_err()
        {
            eprintln!("local calendar dispatch failed");
        }
        if let Some(digest) = &self.digest
            && let Err(err) = digest.dispatch(self).await
        {
            eprintln!("morning digest: {err}");
        }
        if let Some(meeting) = &self.meeting_protocol
            && meeting.dispatch(self).await.is_err()
        {
            eprintln!("meeting protocol dispatch failed");
        }
        if let Err(err) = self.dispatch_web().await {
            eprintln!("web dispatch: {err}");
        }
    }

    /// Run the opt-in chat consumer separately so an in-flight model request
    /// does not block the flow driver or browser decision ingress.
    pub async fn drive_chat_replies(self: &Arc<Self>) {
        let _consumer = self.chat_replies.lock().await;
        loop {
            let delay = match crate::chat::step_replies(self, self.chat_think.as_ref()).await {
                Ok(true) => continue,
                Ok(false) => Duration::from_millis(200),
                Err(err) => {
                    if let Some(err) = err.downcast_ref::<cynosure_llm_client::ThinkError>() {
                        eprintln!("chat reply failed; message remains queued: {err}");
                    } else {
                        eprintln!("chat reply failed; message remains queued");
                    }
                    Duration::from_secs(15)
                }
            };
            tokio::time::sleep(delay).await;
        }
    }

    async fn dispatch_web(&self) -> Result<()> {
        let mut cursor = self.web.cursor().await?;
        for command in self.web.read_after(cursor, 128).await? {
            // Interactive commands have an independent consumer: a decision
            // replies to the exact command even after this reader advances.
            if command.node() == crate::authored_workflows::mail_report::CAPABILITY {
                let through = self.chat.schedule_window_end(&command.invocation().run)?;
                let outcome = match through {
                    Some(through) => match crate::mail_statistics::report(self, through).await {
                        Ok(message) => NodeOutcome::Succeeded {
                            outputs: [("message".into(), Value::Text(message))].into(),
                        },
                        Err(_) => NodeOutcome::Failed {
                            message: "could not read mail statistics".into(),
                        },
                    },
                    None => NodeOutcome::Failed {
                        message: "mail statistics require a pinned schedule run".into(),
                    },
                };
                self.web.reply(&command, outcome).await?;
            } else if matches!(
                command.node(),
                "notify"
                    | TIMED_NOTICE
                    | "show"
                    | crate::chat::mail_notice::NAME
                    | morning_digest::WIDGET
            ) {
                crate::chat::publish(self, &command).await?;
                self.web
                    .reply(
                        &command,
                        NodeOutcome::Succeeded {
                            outputs: Bindings::new(),
                        },
                    )
                    .await?;
            }
            if !self.web.acknowledge(cursor, command.sequence()).await? {
                break;
            }
            cursor = command.sequence();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cynosure_contract::{
        flow::{Node, Trigger},
        slot::{SlotChange, SlotReadSpec},
    };

    #[tokio::test]
    async fn real_host_reads_exact_slot_and_does_not_choose_an_ambiguous_one() {
        std::fs::create_dir_all("tmp").unwrap();
        let dir = tempfile::tempdir_in("tmp").unwrap();
        let storage = UserStorage::new(
            dir.path().join("reader.sqlite"),
            Arc::new(DemoClock::System),
        )
        .unwrap();
        let host = UserHost::open(&storage, Arc::new(NoModel), |_| Ok(())).unwrap();
        let entity = host.memory.reserve_entity("host-test", "person").unwrap();
        host.memory
            .put_source("fixture", "Synthetic addresses")
            .unwrap();
        let contact =
            |email: &str| Value::Record([("email".into(), Value::Text(email.into()))].into());
        for (name, address) in [
            ("corporate", "office@example.invalid"),
            ("personal", "home@example.invalid"),
        ] {
            host.memory
                .apply_trusted_slot(
                    "fixture",
                    SlotChange::Set {
                        entity: entity.clone(),
                        name: name.try_into().unwrap(),
                        slot: Slot {
                            type_id: "Contact".into(),
                            value: contact(address),
                        },
                    },
                )
                .unwrap();
        }
        for (label, name) in [
            ("named", Some("corporate")),
            ("ambiguous", None),
            ("missing", Some("other")),
        ] {
            let run = RunId(label.into());
            host.start(
                run.clone(),
                Flow {
                    title: None,
                    trigger: Trigger::Manual,
                    entry: "read".into(),
                    nodes: [(
                        "read".into(),
                        Node::SlotRead {
                            spec: SlotReadSpec {
                                selector: SlotSelector {
                                    name: name.map(|n| n.try_into().unwrap()),
                                    type_id: "Contact".into(),
                                },
                                value_schema: Type::Record([("email".into(), Type::Text)].into()),
                            },
                        },
                    )]
                    .into(),
                    control_edges: Default::default(),
                    data_edges: vec![],
                    titles: Default::default(),
                },
                Start::Manual([("entity".into(), Value::EntityRef(entity.clone()))].into()),
            )
            .await
            .unwrap();
            let result = host.executor.poll(&run, 1).await;
            if label == "ambiguous" {
                let Err(cynosure_flow_executor::Error::Slot(SlotLookupError::Ambiguous(names))) =
                    result
                else {
                    panic!("unnamed read should report ambiguity")
                };
                assert_eq!(
                    names.iter().map(SlotName::as_str).collect::<Vec<_>>(),
                    ["corporate", "personal"]
                );
                continue;
            }
            match (label, result.unwrap().status) {
                ("named", Status::Completed { outputs }) => assert_eq!(
                    outputs["value"],
                    Value::Optional(Some(Box::new(contact("office@example.invalid"))))
                ),
                ("missing", Status::Completed { outputs }) => {
                    assert_eq!(outputs["value"], Value::Optional(None))
                }
                (_, status) => panic!("unexpected status: {status:?}"),
            }
        }
    }
}
