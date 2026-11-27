//! App-owned proposal, activation and start policy. Git and trial execution
//! belong to separate adapters; neither holds chat decision authority.
use std::{collections::BTreeMap, sync::Arc};

use cynosure_contract::{
    channel::RunId,
    chat::{ChatDecision, ChatLink},
    flow::Trigger,
    plugin::PluginRegistration,
    types::Bindings,
};
use cynosure_flow_executor::{
    Start,
    checker::{CheckedFlow, Diagnostic, Registry, check_json},
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{Result, UserHost};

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

/// One trusted adapter per user. Lookup by full commit only; do not return a
/// draft, resolve HEAD or parse/re-serialize the original document bytes.
pub trait WorkflowVersions: Send + Sync {
    fn exact(&self, version: &WorkflowVersion) -> Result<Option<WorkflowSnapshot>>;

    /// Optional summary of a completed isolated trial of this exact version.
    fn try_summary(&self, _version: &WorkflowVersion) -> Result<Option<String>> {
        Ok(None)
    }
}

#[derive(Clone)]
pub struct AuthoredWorkflows {
    actor: String,
    versions: Arc<dyn WorkflowVersions>,
    review: Arc<dyn Fn(&WorkflowSnapshot) -> Registry + Send + Sync>,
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
            versions,
            review: Arc::new(review),
        }
    }
}

pub(crate) struct Installed {
    pub(crate) config: AuthoredWorkflows,
    pub(crate) plugins: BTreeMap<String, PluginRegistration>,
    pub(crate) components: cynosure_base_types::ComponentCatalog,
    pub(crate) transition: tokio::sync::Mutex<()>,
}

#[derive(Debug)]
pub enum WorkflowError {
    Uninstalled,
    WrongActor,
    MissingVersion,
    InvalidVersion,
    ChangedSnapshot,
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
    fn exact(&self, version: &WorkflowVersion) -> Result<WorkflowSnapshot> {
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

    fn check(&self, snapshot: &WorkflowSnapshot) -> Result<CheckedFlow> {
        let mut registry = (self.config.review)(snapshot);
        // Review selects capabilities; the live installation owns descriptors.
        registry.plugins = self.plugins.clone();
        registry.components = self.components.clone();
        let checked = check_json(&snapshot.document, &registry)
            .map_err(|d| WorkflowError::Rejected(Box::new(d)))?;
        match checked.flow.trigger {
            Trigger::Manual => Ok(checked),
            Trigger::Schedule { .. } => Err(WorkflowError::UnsupportedTrigger("schedule").into()),
            Trigger::PluginEvent { .. } => {
                Err(WorkflowError::UnsupportedTrigger("plugin_event").into())
            }
        }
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

    /// Agent-facing proposal hook, not a decision or start capability. The
    /// host tool adapter selects the exact saved version (no mutable ref).
    pub async fn propose_workflow(
        &self,
        version: WorkflowVersion,
        reply_to: Option<ChatLink>,
    ) -> Result<ChatLink> {
        let authored = self.authored()?;
        let _guard = authored.transition.lock().await;
        let snapshot = authored.exact(&version)?;
        let checked = authored.check(&snapshot)?;
        self.executor.validate_flow(checked.flow.clone())?;
        let trial = authored.config.versions.try_summary(&version)?;
        self.chat.publish_workflow(
            &authored.config.actor,
            self.clock.now_ms(),
            snapshot,
            checked,
            trial,
            reply_to,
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
                Ok(self.executor.validate_flow(checked.flow)?)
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
                Ok(self.executor.validate_flow(checked.flow)?)
            })
    }

    /// Trusted manual trigger. No start if the rule is disabled or absent.
    /// All other trigger kinds are rejected at admission, not installed inertly.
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

    pub async fn authored_run_version(&self, run: &RunId) -> Result<Option<WorkflowVersion>> {
        use cynosure_contract::journal::Journal;
        if self.journal.load_checkpoint(run.clone()).await?.is_none() {
            return Ok(None);
        }
        self.chat.workflow_run_version(run)
    }
}
