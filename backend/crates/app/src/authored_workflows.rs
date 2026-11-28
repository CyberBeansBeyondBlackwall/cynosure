//! App-owned proposal, activation and start policy. Git and trial execution
//! belong to separate adapters; neither holds chat decision authority.
use std::{collections::BTreeMap, sync::Arc};

use cynosure_contract::{
    channel::{Direction, Payload, RunId, StreamKey},
    chat::{ChatDecision, ChatLink},
    flow::{Flow, Trigger},
    journal::{CursorAdvance, CursorKey, Journal},
    plugin::PluginRegistration,
    types::Bindings,
};
use cynosure_flow_executor::{
    Start,
    checker::{CheckedFlow, Diagnostic, Registry, check_json},
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{Result, UserHost, workflow_try};

pub(crate) mod mail_report;
pub(crate) mod meeting;
pub(crate) mod scenarios;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WorkflowVersion {
    pub name: String,
    pub commit: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowSnapshot {
    pub version: WorkflowVersion,
    pub document: String,
}

pub(crate) struct ScheduledMeeting {
    pub(crate) inputs: cynosure_contract::types::Bindings,
    pub(crate) approved_at: Option<i64>,
}

/// One trusted adapter per user. Lookup by full commit only; do not return a
/// draft, resolve HEAD or parse/re-serialize the original document bytes.
pub trait WorkflowVersions: Send + Sync {
    fn exact(&self, version: &WorkflowVersion) -> Result<Option<WorkflowSnapshot>>;
}

type Review = dyn Fn(Option<&WorkflowSnapshot>) -> Registry + Send + Sync;

#[derive(Clone)]
pub struct AuthoredWorkflows {
    actor: String,
    #[cfg(unix)]
    chat_mail: bool,
    #[cfg(unix)]
    repo: Option<Arc<crate::workflow_repo::WorkflowRepo>>,
    versions: Arc<dyn WorkflowVersions>,
    review: Arc<Review>,
}

impl AuthoredWorkflows {
    /// `actor` is provisioned account identity, never browser/model input.
    /// Review may attach slot facts only for the provided exact snapshot.
    pub fn new(
        actor: String,
        versions: Arc<dyn WorkflowVersions>,
        review: impl Fn(&WorkflowSnapshot) -> Registry + Send + Sync + 'static,
    ) -> Self {
        Self {
            actor,
            #[cfg(unix)]
            chat_mail: false,
            #[cfg(unix)]
            repo: None,
            versions,
            review: Arc::new(move |snapshot| snapshot.map_or_else(Registry::default, &review)),
        }
    }
}

#[cfg(unix)]
struct LocalAndStarterVersions {
    local: Arc<crate::workflow_repo::WorkflowRepo>,
    starters: Arc<dyn WorkflowVersions>,
}

#[cfg(unix)]
impl WorkflowVersions for LocalAndStarterVersions {
    fn exact(&self, version: &WorkflowVersion) -> Result<Option<WorkflowSnapshot>> {
        if let Some(starter) = self.starters.exact(version)? {
            return Ok(Some(starter));
        }
        self.local.exact(version)
    }
}

#[cfg(unix)]
impl AuthoredWorkflows {
    pub(crate) fn with_baseline_review(
        mut self,
        review: impl Fn() -> Registry + Send + Sync + 'static,
    ) -> Self {
        let exact = self.review;
        self.review = Arc::new(move |snapshot| match snapshot {
            Some(_) => exact(snapshot),
            None => review(),
        });
        self
    }

    pub(crate) fn with_chat_repo(mut self, repo: Arc<crate::workflow_repo::WorkflowRepo>) -> Self {
        self.chat_mail = true;
        self.repo = Some(repo.clone());
        self.versions = Arc::new(LocalAndStarterVersions {
            local: repo,
            starters: self.versions,
        });
        self
    }
}

pub(crate) struct Installed {
    pub(crate) config: AuthoredWorkflows,
    pub(crate) plugins: BTreeMap<String, PluginRegistration>,
    pub(crate) components: cynosure_base_types::ComponentCatalog,
    pub(crate) scheduler_zone: Option<chrono_tz::Tz>,
    pub(crate) transition: tokio::sync::Mutex<()>,
}

#[derive(Debug)]
pub enum WorkflowError {
    Uninstalled,
    WrongActor,
    MissingVersion,
    InvalidVersion,
    ChangedSnapshot,
    MismatchedTrial,
    UnsupportedTrigger(&'static str),
    Rejected(Box<Diagnostic>),
    Stale,
}

impl std::fmt::Display for WorkflowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedTrigger(kind) => {
                write!(f, "authored trigger is not installed: {kind}")
            }
            Self::Rejected(d) => write!(f, "{}: {}", d.pointer, d.message),
            other => write!(f, "authored workflow: {other:?}"),
        }
    }
}
impl std::error::Error for WorkflowError {}

impl Installed {
    pub(crate) fn exact(&self, version: &WorkflowVersion) -> Result<WorkflowSnapshot> {
        if version.name.is_empty()
            || !matches!(version.commit.len(), 40 | 64)
            || !version
                .commit
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        {
            return Err(WorkflowError::InvalidVersion.into());
        }
        let snapshot = self
            .config
            .versions
            .exact(version)?
            .ok_or(WorkflowError::MissingVersion)?;
        if snapshot.version != *version {
            return Err(WorkflowError::ChangedSnapshot.into());
        }
        Ok(snapshot)
    }

    pub(crate) fn check(&self, snapshot: &WorkflowSnapshot) -> Result<CheckedFlow> {
        let registry = self.registry(Some(snapshot));
        let checked = check_json(&snapshot.document, &registry)
            .map_err(|d| WorkflowError::Rejected(Box::new(d)))?;
        let has_meeting_join = checked.flow.nodes.values().any(|node| {
            matches!(node, cynosure_contract::flow::Node::Plugin { node, .. }
                if node == &crate::meeting_protocol::join_node())
        });
        if (has_meeting_join
            || matches!(
                checked.flow.trigger,
                Trigger::Once {
                    on_approval: true,
                    ..
                }
            ))
            && !meeting::supports(&checked.flow)
        {
            return Err(WorkflowError::UnsupportedTrigger(
                "joining a meeting requires the approved one-shot capture graph",
            )
            .into());
        }
        match checked.flow.trigger {
            Trigger::Schedule { .. } if self.scheduler_zone.is_none() => {
                Err(WorkflowError::UnsupportedTrigger("schedule").into())
            }
            Trigger::Once { .. } if self.scheduler_zone.is_none() => {
                Err(WorkflowError::UnsupportedTrigger("once").into())
            }
            _ => Ok(checked),
        }
    }

    fn meeting_authoring(&self) -> bool {
        self.config.chat_mail
            && self.scheduler_zone.is_some()
            && self.plugins.get("meeting").is_some_and(|plugin| {
                plugin
                    .nodes
                    .iter()
                    .any(|node| node.key == crate::meeting_protocol::join_node())
            })
    }

    pub(crate) fn registry(&self, snapshot: Option<&WorkflowSnapshot>) -> Registry {
        let mut registry = (self.config.review)(snapshot);
        // Only host-reviewed metadata is used; descriptors come from the installation.
        registry.plugins = self.plugins.clone();
        registry.components = self.components.clone();
        #[cfg(unix)]
        if self.config.chat_mail {
            use cynosure_flow_executor::checker::{Capability, Effect};
            for node in [
                crate::host::notification_node(),
                crate::chat::mail_notice::node(),
            ] {
                registry.capabilities.insert(
                    node,
                    Capability {
                        effect: Effect::Ordinary,
                        approval_supported: false,
                        slot_command_supported: false,
                        wait: None,
                    },
                );
            }
        }
        #[cfg(unix)]
        if self.config.chat_mail && self.scheduler_zone.is_some() {
            use cynosure_flow_executor::checker::{Capability, Effect};
            registry.capabilities.insert(
                mail_report::node(),
                Capability {
                    effect: Effect::Ordinary,
                    approval_supported: false,
                    slot_command_supported: false,
                    wait: None,
                },
            );
        }
        if self.meeting_authoring()
            && snapshot.is_none_or(|snapshot| {
                serde_json::from_str::<cynosure_contract::flow::Flow>(&snapshot.document)
                    .is_ok_and(|flow| matches!(flow.trigger, Trigger::Once { .. }))
            })
        {
            use cynosure_flow_executor::checker::{Capability, Effect};
            for (node, approval_supported) in [
                (crate::meeting_protocol::join_node(), true),
                (meeting::store_node(), false),
                (meeting::notify_node(), false),
            ] {
                registry.capabilities.insert(
                    node,
                    Capability {
                        effect: Effect::Ordinary,
                        approval_supported,
                        slot_command_supported: false,
                        wait: None,
                    },
                );
            }
        }
        registry
    }

    fn recheck(&self, shown: &WorkflowSnapshot) -> Result<CheckedFlow> {
        let exact = self.exact(&shown.version)?;
        if exact != *shown {
            return Err(WorkflowError::ChangedSnapshot.into());
        }
        self.check(&exact)
    }

    fn authorize(&self, actor: &str) -> Result<()> {
        if actor != self.config.actor {
            return Err(WorkflowError::WrongActor.into());
        }
        Ok(())
    }
}

/// Profile revisions are opaque journal positions. Mutations must echo the
/// shown revision; stale or replayed requests cannot undo a newer action.
#[derive(Debug, Serialize, TS)]
pub struct WorkflowRule {
    pub name: String,
    pub revision: String,
    pub version: WorkflowVersion,
    pub enabled: bool,
    pub restore: Vec<WorkflowVersion>,
}

#[derive(Debug, Deserialize, TS)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkflowRuleUpdate {
    Disable {
        name: String,
        revision: String,
    },
    Revert {
        name: String,
        revision: String,
    },
    Restore {
        name: String,
        revision: String,
        commit: String,
    },
}

impl UserHost {
    fn authored(&self) -> Result<&Installed> {
        self.authored_workflows
            .as_ref()
            .ok_or_else(|| WorkflowError::Uninstalled.into())
    }

    #[cfg(unix)]
    pub(crate) fn chat_authoring_context(&self) -> Option<(&str, Registry)> {
        let installed = self.authored().ok()?;
        installed.repo().ok()?;
        let mut registry = installed.registry(None);
        for plugin in registry.plugins.values_mut() {
            plugin
                .nodes
                .retain(|node| registry.capabilities.contains_key(&node.key));
        }
        registry
            .plugins
            .retain(|_, plugin| !plugin.nodes.is_empty() || !plugin.events.is_empty());
        Some((&installed.config.actor, registry))
    }

    #[cfg(unix)]
    pub(crate) fn checked_authored_workflow(
        &self,
        version: &WorkflowVersion,
    ) -> Result<CheckedFlow> {
        let authored = self.authored()?;
        authored.check(&authored.exact(version)?)
    }

    /// Host-facing proposal hook, not a decision or start capability. The
    /// host tool adapter selects the exact saved version (no mutable ref).
    pub async fn propose_workflow(
        &self,
        version: WorkflowVersion,
        reply_to: Option<ChatLink>,
    ) -> Result<ChatLink> {
        self.propose_workflow_with_trial(version, reply_to, None)
            .await
    }

    /// Publish a pending decision with optional evidence from this exact version.
    pub async fn propose_workflow_with_trial(
        &self,
        version: WorkflowVersion,
        reply_to: Option<ChatLink>,
        trial: Option<&WorkflowTrial>,
    ) -> Result<ChatLink> {
        self.publish_workflow_proposal(
            version,
            crate::chat::ProposalLink {
                reply_to,
                authoring: None,
            },
            trial,
        )
        .await
    }

    pub(crate) async fn publish_workflow_proposal(
        &self,
        version: WorkflowVersion,
        link: crate::chat::ProposalLink,
        trial: Option<&WorkflowTrial>,
    ) -> Result<ChatLink> {
        let authored = self.authored()?;
        let _guard = authored.transition.lock().await;
        let snapshot = authored.exact(&version)?;
        let checked = authored.check(&snapshot)?;
        self.executor.validate_flow(checked.flow.clone())?;
        let trial = match trial {
            Some(trial) => trial.caption_for(&snapshot, &checked.flow)?,
            None => None,
        };
        self.chat.publish_workflow(
            &authored.config.actor,
            self.clock.as_ref(),
            snapshot,
            checked,
            trial,
            link,
        )
    }

    /// Trusted web ingress only. `false` means this page has no workflow
    /// authority and may be handled by the existing chat decision consumer.
    pub(crate) async fn decide_workflow(&self, actor: &str, request: ChatDecision) -> Result<bool> {
        if !self.chat.is_workflow_page(request.target.page)? {
            return Ok(false);
        }
        let authored = self.authored()?;
        authored.authorize(actor)?;
        let _guard = authored.transition.lock().await;
        self.chat
            .decide_workflow(actor, self.clock.now_ms(), request, |shown| {
                let checked = authored.recheck(shown)?;
                self.executor.validate_flow(checked.flow.clone())?;
                Ok(checked)
            })?;
        Ok(true)
    }

    pub(crate) fn workflow_rules(&self, actor: &str) -> Result<Vec<WorkflowRule>> {
        let Some(authored) = &self.authored_workflows else {
            return Ok(vec![]);
        };
        authored.authorize(actor)?;
        self.chat.workflow_rules(actor)
    }

    pub(crate) async fn update_workflow_rule(
        &self,
        actor: &str,
        update: WorkflowRuleUpdate,
    ) -> Result<()> {
        let authored = self.authored()?;
        authored.authorize(actor)?;
        let _guard = authored.transition.lock().await;
        self.chat
            .update_workflow_rule(actor, self.clock.now_ms(), update, |shown| {
                let checked = authored.recheck(shown)?;
                self.executor.validate_flow(checked.flow.clone())?;
                Ok(checked)
            })
    }

    /// Trusted manual trigger. No start if the rule is disabled or absent.
    /// An event workflow cannot be started through this entry point.
    pub async fn start_authored_manual(
        &self,
        name: &str,
        bindings: Bindings,
    ) -> Result<Option<RunId>> {
        let authored = self.authored()?;
        let _guard = authored.transition.lock().await;
        let Some((sequence, snapshot)) =
            self.chat.enabled_workflow(&authored.config.actor, name)?
        else {
            return Ok(None);
        };
        let checked = authored.recheck(&snapshot)?;
        if checked.flow.trigger != Trigger::Manual {
            return Err(WorkflowError::UnsupportedTrigger("manual start of event workflow").into());
        }
        let run = RunId(format!("authored/{}", uuid::Uuid::new_v4()));
        // Persist identity before the executor commits a recoverable checkpoint.
        // An interrupted attempt may leave a reservation, but never a run
        // without a pin. Only runs with checkpoints are exposed below.
        self.chat
            .pin_workflow_run(&authored.config.actor, sequence, &run, &snapshot.version)?;
        self.executor
            .start(run.clone(), checked.flow, Start::Manual(bindings))
            .await?;
        Ok(Some(run))
    }

    #[cfg(unix)]
    pub(crate) fn chat_schedule_zone(&self) -> Option<chrono_tz::Tz> {
        self.authored_workflows.as_ref()?.scheduler_zone
    }

    pub(crate) fn chat_meeting_zone(&self) -> Option<chrono_tz::Tz> {
        let authored = self.authored_workflows.as_ref()?;
        authored
            .meeting_authoring()
            .then_some(chrono_tz::Europe::Moscow)
    }

    pub(crate) fn scheduled_meeting(&self, run: &RunId) -> Result<Option<ScheduledMeeting>> {
        let Some(authored) = &self.authored_workflows else {
            return Ok(None);
        };
        if !authored.meeting_authoring() {
            return Ok(None);
        }
        let Some((shown, due_ms)) = self
            .chat
            .approved_once_snapshot(&authored.config.actor, run)?
        else {
            return Ok(None);
        };
        let checked = authored.recheck(&shown)?;
        match checked.flow.trigger {
            Trigger::Once {
                inputs,
                on_approval,
                ..
            } if meeting::supports(&serde_json::from_str(&shown.document)?) => {
                Ok(Some(ScheduledMeeting {
                    inputs,
                    approved_at: on_approval.then_some(due_ms),
                }))
            }
            Trigger::Once { .. } => Ok(None),
            _ => Err(WorkflowError::ChangedSnapshot.into()),
        }
    }

    #[cfg(unix)]
    pub(crate) async fn run_chat_schedule(
        &self,
        user: &cynosure_contract::chat::ChatMessage,
    ) -> Result<bool> {
        let authored = self.authored()?;
        let _guard = authored.transition.lock().await;
        let run = RunId(format!("authored/chat/{}", user.id.0));
        if self.journal.load_checkpoint(run.clone()).await?.is_some() {
            return Ok(true);
        }
        let actor = &authored.config.actor;
        let before = user.position.parse()?;
        let target = match user.reply_to {
            Some(link) => self
                .chat
                .authored_turn_target(actor, link, before)?
                .map(|t| t.snapshot),
            None => self.chat.latest_authored_proposal(actor, before)?,
        };
        let Some(target) = target else {
            return Ok(false);
        };
        let Some((activation, enabled)) =
            self.chat.enabled_workflow(actor, &target.version.name)?
        else {
            return Ok(false);
        };
        if enabled != target {
            return Ok(false);
        }
        let checked = authored.recheck(&enabled)?;
        if !matches!(checked.flow.trigger, Trigger::Schedule { .. }) {
            return Ok(false);
        }
        self.start_authored_schedule(
            activation,
            run,
            enabled.version,
            checked,
            user.at_ms.parse()?,
            false,
        )
        .await?;
        Ok(true)
    }

    pub(crate) fn authored_work_schedule(
        &self,
        zone: chrono_tz::Tz,
        date: chrono::NaiveDate,
    ) -> Result<Vec<crate::scheduler::Occurrence>> {
        use crate::scheduler::Occurrence;
        use chrono::{DateTime, Utc};
        let Some(authored) = &self.authored_workflows else {
            return Ok(vec![]);
        };
        let actor = &authored.config.actor;
        let mut rows = Vec::new();
        for (name, run) in self.chat.scheduled_scenario_runs(actor, date, zone)? {
            let Some(at) = run.at.as_deref() else {
                continue;
            };
            rows.push(Occurrence {
                id: run.id,
                event: name,
                at: at.parse()?,
                triggered: true,
            });
        }
        for (_, snapshot, last) in self.chat.enabled_schedules(actor)? {
            let flow: cynosure_contract::flow::Flow = serde_json::from_str(&snapshot.document)?;
            let Trigger::Schedule {
                expression,
                time_zone,
            } = flow.trigger
            else {
                continue;
            };
            let cron = cynosure_base_types::parse_schedule_cron(&expression)?;
            let schedule_zone = time_zone.parse()?;
            let midnight = crate::morning_digest::local_midnight(zone, date)?.timestamp_millis();
            let mut last = last.max(midnight - 1);
            loop {
                let next = crate::scheduler::next_after(&cron, schedule_zone, last)?;
                let at =
                    DateTime::<Utc>::from_timestamp_millis(next).ok_or("invalid schedule time")?;
                if at.with_timezone(&zone).date_naive() != date {
                    break;
                }
                rows.push(Occurrence {
                    id: snapshot.version.name.clone(),
                    event: snapshot.version.name.clone(),
                    at,
                    triggered: false,
                });
                last = next;
            }
        }
        Ok(rows)
    }

    pub(crate) async fn dispatch_authored_schedules(&self) -> Result<()> {
        let Some(authored) = &self.authored_workflows else {
            return Ok(());
        };
        if authored.scheduler_zone.is_none() {
            return Ok(());
        }
        let _guard = authored.transition.lock().await;
        let actor = &authored.config.actor;
        let now = self.clock.now_ms();
        for (activation, snapshot, last) in self.chat.enabled_schedules(actor)? {
            let flow: cynosure_contract::flow::Flow = serde_json::from_str(&snapshot.document)?;
            let at = match &flow.trigger {
                Trigger::Schedule {
                    expression,
                    time_zone,
                } => {
                    let cron = cynosure_base_types::parse_schedule_cron(expression)?;
                    crate::scheduler::next_after(&cron, time_zone.parse()?, last)?
                }
                Trigger::Once {
                    on_approval: true, ..
                } => last,
                Trigger::Once { at, .. } => crate::scheduler::once_at_ms(at)?,
                _ => return Err(WorkflowError::ChangedSnapshot.into()),
            };
            if at <= now {
                let checked = authored.recheck(&snapshot)?;
                let run = RunId(format!("authored/schedule/{activation}/{at}"));
                self.start_authored_schedule(activation, run, snapshot.version, checked, at, true)
                    .await?;
            }
        }
        Ok(())
    }

    async fn start_authored_schedule(
        &self,
        activation: i64,
        run: RunId,
        version: WorkflowVersion,
        checked: CheckedFlow,
        through_ms: i64,
        scheduled: bool,
    ) -> Result<()> {
        use crate::scheduler::AuthoredStart;
        let start = match (&checked.flow.trigger, scheduled) {
            (Trigger::Once { .. }, true) => AuthoredStart::Once {
                fired_at_ms: self.clock.now_ms(),
            },
            (Trigger::Schedule { .. }, true) => AuthoredStart::Recurring,
            (Trigger::Schedule { .. }, false) => AuthoredStart::Manual,
            _ => return Err(WorkflowError::ChangedSnapshot.into()),
        };
        self.chat.reserve_schedule_start(
            &self.authored()?.config.actor,
            activation,
            &run,
            &version,
            through_ms,
            start,
        )?;
        let input = if matches!(checked.flow.trigger, Trigger::Schedule { .. }) {
            Start::ScheduleOccurrence {
                id: version.name.clone(),
                at: chrono::DateTime::from_timestamp_millis(through_ms)
                    .ok_or("invalid schedule occurrence timestamp")?
                    .to_rfc3339(),
            }
        } else {
            Start::Schedule
        };
        match self.executor.start(run.clone(), checked.flow, input).await {
            Ok(_) => Ok(()),
            Err(cynosure_flow_executor::Error::Conflict)
                if self.authored_run_version(&run).await?.as_ref() == Some(&version) =>
            {
                Ok(())
            }
            Err(err) => Err(err.into()),
        }
    }

    pub(crate) async fn dispatch_authored_events(&self) -> Result<()> {
        let Some(authored) = &self.authored_workflows else {
            return Ok(());
        };
        let _guard = authored.transition.lock().await;
        let actor = &authored.config.actor;
        let mut failure = None;
        for (activation, snapshot, plugin, event) in self.chat.enabled_event_workflows(actor)? {
            if let Err(err) = self
                .dispatch_authored_route(authored, activation, &snapshot, plugin, event)
                .await
            {
                failure.get_or_insert(err);
            }
        }
        failure.map_or(Ok(()), Err)
    }

    async fn dispatch_authored_route(
        &self,
        authored: &Installed,
        activation: i64,
        snapshot: &WorkflowSnapshot,
        plugin: String,
        event: String,
    ) -> Result<()> {
        // If an installation was removed, fail closed without consuming its
        // events. An operator can restore it or explicitly disable the rule.
        let schema = authored
            .plugins
            .get(&plugin)
            .and_then(|p| p.events.get(&event))
            .ok_or(WorkflowError::UnsupportedTrigger(
                "event registration missing",
            ))?;
        let reader = crate::chat::event_reader(activation);
        let stream = StreamKey {
            plugin: plugin.clone(),
            direction: Direction::Inbound,
        };
        let key = CursorKey {
            reader: reader.clone(),
            stream: stream.clone(),
        };
        let mut cursor = self.journal.cursor(key.clone()).await?;
        for envelope in self.journal.read_after(stream, cursor, 128).await? {
            let sequence = envelope.sequence;
            if let Payload::Event {
                event: name,
                run: None,
                value,
            } = envelope.payload
                && name == event
                && cynosure_base_types::value_matches_type(&value, schema)
            {
                let checked = authored.recheck(snapshot)?;
                if checked.flow.trigger
                    != (Trigger::PluginEvent {
                        plugin: plugin.clone(),
                        event: event.clone(),
                    })
                {
                    return Err(WorkflowError::ChangedSnapshot.into());
                }
                let run = RunId(format!("{reader}/{sequence}"));
                self.chat.reserve_workflow_event(
                    &authored.config.actor,
                    activation,
                    &run,
                    &snapshot.version,
                )?;
                match self
                    .executor
                    .start(
                        run,
                        checked.flow,
                        Start::SelectedPluginEvent {
                            reader: reader.clone(),
                            sequence,
                        },
                    )
                    .await
                {
                    Ok(_) => (),
                    Err(cynosure_flow_executor::Error::Conflict) => break,
                    Err(err) => return Err(err.into()),
                }
            } else if !self
                .journal
                .advance_cursor(CursorAdvance {
                    key: key.clone(),
                    expected: cursor,
                    through: sequence,
                })
                .await?
            {
                break;
            }
            cursor = sequence;
        }
        Ok(())
    }

    pub(crate) fn authored_schedule_zone(&self, run: &RunId) -> Result<Option<chrono_tz::Tz>> {
        self.chat.workflow_schedule_time_zone(run)
    }

    pub async fn authored_run_version(&self, run: &RunId) -> Result<Option<WorkflowVersion>> {
        if self.journal.load_checkpoint(run.clone()).await?.is_none() {
            return Ok(None);
        }
        self.chat.workflow_run_version(run)
    }
}

/// Host-issued trial evidence. The report cannot be replaced or modified before
/// using it to describe the preview on a proposal.
pub struct WorkflowTrial(workflow_try::TrialReport);

impl WorkflowTrial {
    pub fn report(&self) -> &workflow_try::TrialReport {
        &self.0
    }

    fn caption_for(
        &self,
        snapshot: &WorkflowSnapshot,
        #[cfg_attr(not(unix), allow(unused_variables))] flow: &Flow,
    ) -> Result<Option<String>> {
        use sha2::{Digest, Sha256};
        let revision = &self.0.revision;
        if revision.name() != snapshot.version.name
            || revision.commit() != snapshot.version.commit
            || revision.document_sha256()
                != format!("{:x}", Sha256::digest(snapshot.document.as_bytes()))
        {
            return Err(WorkflowError::MismatchedTrial.into());
        }
        #[cfg(unix)]
        if self.0.simulation == crate::chat::GRAPH_SIMULATION
            && matches!(&flow.trigger, Trigger::PluginEvent { plugin, event }
                if plugin == crate::mail::PLUGIN && event == crate::mail::RECEIVED)
        {
            use workflow_try::{Origin, Outcome};
            let [first, second] = self.0.runs.as_slice() else {
                return Ok(None);
            };
            if [first, second].iter().all(|run| {
                run.origin == Origin::Synthetic && matches!(run.outcome, Outcome::Completed { .. })
            }) {
                let actions = (
                    first.proposed_actions.as_slice(),
                    second.proposed_actions.as_slice(),
                );
                if let ([action], []) | ([], [action]) = actions
                    && action.node == crate::chat::mail_notice::node()
                {
                    return Ok(Some(
                        "На двух тестовых письмах уведомил бы об одном.".into(),
                    ));
                }
            }
        }
        Ok(None)
    }
}

impl UserHost {
    /// Try only a pinned document. The host supplies cooperative simulation
    /// adapters, never live plugin transports or approval handles.
    pub async fn try_workflow(
        &self,
        version: &WorkflowVersion,
        cases: Vec<workflow_try::Case>,
        sandbox: workflow_try::Sandbox<'_>,
    ) -> Result<WorkflowTrial> {
        let authored = self.authored()?;
        let snapshot = authored.exact(version)?;
        let registry = authored.registry(Some(&snapshot));
        let pinned = workflow_try::Snapshot::from_trusted_load(
            snapshot.version.name,
            snapshot.version.commit,
            snapshot.document.into_bytes().into_boxed_slice(),
        )
        .map_err(|err| format!("trial admission: {err:?}"))?;
        let report = workflow_try::run(pinned, &registry, cases, sandbox)
            .await
            .map_err(|err| format!("trial admission: {err:?}"))?;
        Ok(WorkflowTrial(report))
    }
}

#[cfg(unix)]
mod repository {
    use std::{collections::HashMap, path::Path};

    use cynosure_contract::plugin::NodeKey;
    use cynosure_flow_executor::checker::Capability;

    use super::*;
    use crate::{
        UserStorage,
        workflow_repo::{
            ChatChange, Error, GitCommand, GitOutcome, WorkflowRepo, WriteOutcome, WriteRequest,
        },
    };

    impl WorkflowVersions for WorkflowRepo {
        fn exact(&self, version: &WorkflowVersion) -> Result<Option<WorkflowSnapshot>> {
            match self.load_document(&version.name.parse()?, &version.commit.parse()?) {
                Ok(document) => Ok(Some(WorkflowSnapshot {
                    version: version.clone(),
                    document,
                })),
                Err(Error::MissingWorkflow | Error::Revision) => Ok(None),
                Err(err) => Err(err.into()),
            }
        }
    }

    impl UserStorage {
        /// Opt in to the private repo with the single chat notification capability.
        pub fn with_chat_mail_workflows(self, actor: String, trusted_git: &Path) -> Result<Self> {
            use cynosure_flow_executor::checker::Effect;
            self.install_workflow_repo(
                actor,
                trusted_git,
                [(
                    crate::host::notification_node(),
                    Capability {
                        effect: Effect::Ordinary,
                        approval_supported: false,
                        slot_command_supported: false,
                        wait: None,
                    },
                )]
                .into(),
                true,
            )
        }

        /// Install the authoring repo beside this user's resolved database. The
        /// account, executable and capability metadata are trusted host config.
        pub fn with_workflow_repo(
            self,
            actor: String,
            trusted_git: &Path,
            capabilities: HashMap<NodeKey, Capability>,
        ) -> Result<Self> {
            self.install_workflow_repo(actor, trusted_git, capabilities, false)
        }

        fn install_workflow_repo(
            self,
            actor: String,
            trusted_git: &Path,
            capabilities: HashMap<NodeKey, Capability>,
            chat_mail: bool,
        ) -> Result<Self> {
            let repo = Arc::new(self.open_workflow_repo(trusted_git)?);
            let config = AuthoredWorkflows {
                actor,
                chat_mail,
                versions: repo.clone(),
                repo: Some(repo.clone()),
                review: Arc::new(move |_| Registry {
                    capabilities: capabilities.clone(),
                    ..Registry::default()
                }),
            };
            let mut storage = self.with_authored_workflows(config);
            storage.preference_repo = Some(repo);
            Ok(storage)
        }
    }

    impl Installed {
        pub(crate) fn repo(&self) -> Result<&WorkflowRepo> {
            self.config
                .repo
                .as_deref()
                .ok_or_else(|| WorkflowError::Uninstalled.into())
        }
    }

    impl UserHost {
        #[cfg(test)]
        pub(crate) fn checked_authored_flow(
            &self,
            version: &WorkflowVersion,
        ) -> Result<cynosure_contract::flow::Flow> {
            Ok(self.checked_authored_workflow(version)?.flow)
        }

        /// Resolve the checked private commit and compare to the chat attribution.
        pub(crate) fn attributed_chat_flow(
            &self,
            shown: &WorkflowSnapshot,
        ) -> Result<cynosure_contract::flow::Flow> {
            let authored = self.authored()?;
            let checked = authored.recheck(shown)?;
            Ok(checked.flow)
        }

        /// Check and save an inert draft using only installed host metadata.
        pub fn write_workflow(
            &self,
            request: WriteRequest,
            change: &ChatChange,
        ) -> Result<WriteOutcome> {
            let authored = self.authored()?;
            Ok(authored
                .repo()?
                .write(request, change, &authored.registry(None))?)
        }

        /// Private and typed history operations. This is not a shell interface.
        pub fn workflow_history(
            &self,
            command: GitCommand,
            change: Option<&ChatChange>,
        ) -> Result<GitOutcome> {
            let authored = self.authored()?;
            Ok(authored
                .repo()?
                .git(command, change, &authored.registry(None))?)
        }
    }
}

#[cfg(all(test, unix))]
mod events_tests;
