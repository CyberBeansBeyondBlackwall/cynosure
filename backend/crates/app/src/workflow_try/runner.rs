use std::{collections::BTreeMap, io, sync::Arc, time::Duration};

use cynosure_base_types::{ComponentCatalog, timer_delay_ms, value_matches_type};
use cynosure_contract::{
    approval::ApprovalRequest,
    channel::{Direction, NodeOutcome, Payload, RunId, StreamKey},
    flow::{Flow, Trigger},
    journal::Journal,
    plugin::{NodeRegistration, PluginRegistration},
    slot::{Slot, SlotName, SlotSelector, SlotTypeId},
    think::{Think, ThinkRequest},
    types::{Bindings, DurationValue, EntityId, Ports, Type, Value},
};
use cynosure_flow_executor::{
    CheckedSlot, Executor, Semantics, SlotLookupError, Start, Status,
    checker::{CheckedFlow, Registry, WaitKind},
};
use cynosure_memory_store::{MemoryReader, MemoryStore, SlotLookup};
use cynosure_plugin_channels::SqliteJournal;
use serde::Serialize;
use tokio::time::{Instant, timeout_at};

use super::*;

const MAX_VALUE_BYTES: usize = 256 * 1024;
const MAX_EVIDENCE_BYTES: usize = 4 * 1024 * 1024;
const TRIGGER_READER: &str = "workflow-try/trigger";

/// Run a fixed batch. Each case has a fresh journal and empty sandbox memory.
/// One shared deadline and evidence budget apply to the entire batch. Already
/// recorded evidence is retained on interruption; later cases are not started
/// after the deadline. Timers use a fixed logical clock, not the wall clock.
pub async fn run(
    snapshot: Snapshot,
    registry: &Registry,
    cases: Vec<Case>,
    sandbox: Sandbox<'_>,
) -> Result<TrialReport, AdmissionError> {
    let limits = &sandbox.limits;
    if !sandbox.scratch.is_absolute()
        || !valid_id(sandbox.simulation_id)
        || limits.max_steps_per_case > 4096
        || limits.max_events > 1024
        || limits.max_output_bytes > MAX_EVIDENCE_BYTES
        || limits.max_time > Duration::from_secs(120)
    {
        return Err(AdmissionError::InvalidConfiguration);
    }
    let source = match &sandbox.think {
        ThinkMode::Disabled => ThinkSource::Disabled,
        ThinkMode::GraphPreview { .. } => ThinkSource::DeterministicStub("graph-preview/v1".into()),
        ThinkMode::Deterministic { id, .. } if valid_id(id) => {
            ThinkSource::DeterministicStub(id.clone())
        }
        ThinkMode::Authorized { id, .. } if valid_id(id) => {
            ThinkSource::AuthorizedReadOnly(id.clone())
        }
        _ => return Err(AdmissionError::InvalidConfiguration),
    };
    let mut remaining = limits.max_events;
    for case in &cases {
        remaining = remaining
            .checked_sub(1)
            .and_then(|n| n.checked_sub(case.followups.len()))
            .ok_or(AdmissionError::BatchLimit)?;
    }
    let checked = snapshot.check(registry)?;
    let mut report = TrialReport {
        version: REPORT_VERSION,
        revision: snapshot.revision,
        think: source,
        simulation: sandbox.simulation_id.into(),
        runs: Vec::with_capacity(cases.len()),
    };
    let mut budget = Budget(limits.max_output_bytes);
    let deadline = Instant::now() + limits.max_time;
    let driver = Driver {
        checked,
        registry,
        scratch: sandbox.scratch,
        stubs: sandbox.stubs,
        preview: matches!(sandbox.think, ThinkMode::GraphPreview { .. }),
        think: Arc::new(BoundedThink(sandbox.think)),
        max_steps: limits.max_steps_per_case,
    };
    for (index, case) in cases.into_iter().enumerate() {
        let mut item = RunReport {
            index,
            origin: case.origin,
            started: false,
            steps: 0,
            outcome: incomplete(Limit::Time),
            proposed_actions: vec![],
            prompts: vec![],
        };
        if Instant::now() < deadline {
            item.outcome = timeout_at(deadline, driver.run_case(case, &mut item, &mut budget))
                .await
                .unwrap_or_else(|_| incomplete(Limit::Time));
            // Tokio timeouts are cooperative. Do not call a late synchronous
            // adapter's result complete even if the future returned Ready.
            if Instant::now() >= deadline {
                item.outcome = incomplete(Limit::Time);
            }
        }
        report.runs.push(item);
    }
    Ok(report)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control)
}

struct Driver<'a> {
    checked: CheckedFlow,
    registry: &'a Registry,
    scratch: &'a Path,
    stubs: &'a HashMap<NodeKey, Simulation>,
    preview: bool,
    think: Arc<BoundedThink>,
    max_steps: usize,
}

impl Driver<'_> {
    fn validate_case(&self, case: &Case) -> Result<(), InputError> {
        match (&self.checked.flow.trigger, &case.start) {
            (Trigger::PluginEvent { plugin, event }, TrialStart::Event(input))
                if &input.plugin == plugin && &input.event == event =>
            {
                if !self.valid_event(input) {
                    return Err(InputError::InvalidEvent { followup: None });
                }
            }
            (Trigger::Manual, TrialStart::Manual(inputs)) => {
                let schema = &self.checked.nodes[&self.checked.flow.entry].inputs;
                if !bindings_match(schema, inputs) {
                    return Err(InputError::InvalidStartBindings);
                }
            }
            (Trigger::Schedule { .. } | Trigger::Once { .. }, TrialStart::ScheduleTick) => {}
            _ => return Err(InputError::WrongTrigger),
        }
        for (index, event) in case.followups.iter().enumerate() {
            if !self.valid_event(event) {
                return Err(InputError::InvalidEvent {
                    followup: Some(index),
                });
            }
        }
        Ok(())
    }

    fn valid_event(&self, input: &Event) -> bool {
        self.registry
            .plugins
            .get(&input.plugin)
            .and_then(|reg| reg.events.get(&input.event))
            .is_some_and(|schema| bounded(&input.value) && value_matches_type(&input.value, schema))
    }

    async fn run_case(&self, case: Case, evidence: &mut RunReport, budget: &mut Budget) -> Outcome {
        if let Err(reason) = self.validate_case(&case) {
            return Outcome::Rejected { reason };
        }
        let outcome = self
            .drive(case, evidence, budget)
            .await
            .unwrap_or_else(|reason| Outcome::Failed { reason });
        if matches!(outcome, Outcome::Incomplete { .. }) || budget.take(&outcome) {
            outcome
        } else {
            incomplete(Limit::Output)
        }
    }

    async fn drive(
        &self,
        case: Case,
        evidence: &mut RunReport,
        budget: &mut Budget,
    ) -> Result<Outcome, Failure> {
        let dir = tempfile::Builder::new()
            .prefix("workflow-try-")
            .tempdir_in(self.scratch)
            .map_err(|_| Failure::Journal)?;
        let db = dir.path().join("sandbox.sqlite");
        let catalog = self.registry.components.clone();
        let store = Arc::new(
            MemoryStore::open(&db, catalog.clone(), Default::default())
                .map_err(|_| Failure::Journal)?,
        );
        let journal = Arc::new(SqliteJournal::open(&db).map_err(|_| Failure::Journal)?);
        let (executor, ingress) = Executor::wire(
            journal.clone(),
            if self.preview {
                Arc::new(BoundedThink(ThinkMode::GraphPreview {
                    case: evidence.index,
                }))
            } else {
                self.think.clone()
            },
            Arc::new(SandboxSemantics {
                catalog,
                reader: store.reader(),
            }),
            self.registry.plugins.values().cloned(),
        )
        .map_err(|_| Failure::Start)?;
        // The executor creates a local ingress handle even when none is needed.
        // Never expose it, accept a verdict, or republish a gated command.
        drop(ingress);
        let run = RunId(uuid::Uuid::new_v4().to_string());
        let start = match case.start {
            TrialStart::Event(event) => {
                append_event(&journal, event, None).await?;
                Start::PluginEvent {
                    reader: TRIGGER_READER.into(),
                }
            }
            TrialStart::Manual(inputs) => Start::Manual(inputs),
            TrialStart::ScheduleTick
                if matches!(self.checked.flow.trigger, Trigger::Schedule { .. }) =>
            {
                Start::ScheduleOccurrence {
                    id: "trial".into(),
                    at: "2026-12-10T05:00:00Z".into(),
                }
            }
            TrialStart::ScheduleTick => Start::Schedule,
        };
        for event in case.followups {
            append_event(&journal, event, Some(run.clone())).await?;
        }
        executor
            .start(run.clone(), self.checked.flow.clone(), start)
            .await
            .map_err(|_| Failure::Start)?;
        evidence.started = true;
        let mut last_command = None;
        while evidence.steps < self.max_steps {
            evidence.steps += 1;
            let step = executor.poll(&run, 0).await.map_err(|e| match e {
                cynosure_flow_executor::Error::Think(_) => Failure::Think,
                cynosure_flow_executor::Error::Journal(_) => Failure::Journal,
                _ => Failure::Execution,
            })?;
            let result = match step.status {
                Status::Completed { outputs } => Outcome::Completed { outputs },
                Status::AwaitingApproval(request) => {
                    let prompt = Prompt::Approval(request.into());
                    if !budget.take(&prompt) {
                        return Ok(incomplete(Limit::Output));
                    }
                    evidence.prompts.push(prompt);
                    waiting(Wait::Approval)
                }
                Status::AwaitingReply { request }
                    if last_command.as_ref() != Some(&request.invocation) =>
                {
                    // Status is returned only after the executor commits the
                    // command. No external consumers are attached to that log.
                    last_command = Some(request.invocation.clone());
                    if let Some(outcome) =
                        self.simulate(&journal, request, evidence, budget).await?
                    {
                        return Ok(outcome);
                    }
                    continue;
                }
                Status::AwaitingReply { request } if !step.progressed => {
                    waiting(Wait::ExternalPlugin { node: request.node })
                }
                Status::AwaitingEvent { plugin, event } if !step.progressed => {
                    waiting(Wait::Event { plugin, event })
                }
                Status::AwaitingTimer { deadline_ms } if deadline_ms > 0 => waiting(Wait::Timer {
                    delay_ms: deadline_ms,
                }),
                Status::Denied | Status::Failed { .. } => return Err(Failure::Execution),
                _ => continue,
            };
            return Ok(result);
        }
        Ok(incomplete(Limit::Steps))
    }

    async fn simulate(
        &self,
        journal: &SqliteJournal,
        request: ApprovalRequest,
        evidence: &mut RunReport,
        budget: &mut Budget,
    ) -> Result<Option<Outcome>, Failure> {
        let node = &request.node;
        let wait = self.registry.capabilities[node].wait;
        let action = Invocation::from(&request);
        if wait == Some(WaitKind::HumanReply) {
            let prompt = Prompt::HumanReply(action);
            if !budget.take(&prompt) {
                return Ok(Some(incomplete(Limit::Output)));
            }
            evidence.prompts.push(prompt);
        } else {
            if !budget.take(&action) {
                return Ok(Some(incomplete(Limit::Output)));
            }
            evidence.proposed_actions.push(action);
        }
        let reg = self.registry.plugins[&node.plugin]
            .nodes
            .iter()
            .find(|r| r.key == *node)
            .ok_or(Failure::Execution)?;
        let simulation = if let Some(stub) = self.stubs.get(node) {
            stub(&request)
        } else if !self.preview {
            return Err(Failure::MissingSimulation { node: node.clone() });
        } else if wait.is_some() {
            Simulated::Wait
        } else {
            Simulated::Reply(
                sample_bindings(&reg.outputs)
                    .map_err(|_| Failure::InvalidSimulationOutput { node: node.clone() })?,
            )
        };
        match simulation {
            Simulated::Wait => Ok(Some(waiting(if wait == Some(WaitKind::HumanReply) {
                Wait::HumanReply
            } else {
                Wait::ExternalPlugin { node: node.clone() }
            }))),
            Simulated::Failed => Err(Failure::SimulatedPluginError { node: node.clone() }),
            Simulated::Reply(outputs) => {
                if !bounded(&outputs) {
                    return Ok(Some(incomplete(Limit::Output)));
                }
                if !bindings_match(&reg.outputs, &outputs) {
                    return Err(Failure::InvalidSimulationOutput { node: node.clone() });
                }
                journal
                    .append(
                        inbound(node.plugin.clone()),
                        Payload::Result {
                            invocation: request.invocation,
                            outcome: NodeOutcome::Succeeded { outputs },
                        },
                    )
                    .await
                    .map_err(|_| Failure::Journal)?;
                Ok(None)
            }
        }
    }
}

fn waiting(reason: Wait) -> Outcome {
    Outcome::Waiting { reason }
}
fn incomplete(reason: Limit) -> Outcome {
    Outcome::Incomplete { reason }
}

fn inbound(plugin: String) -> StreamKey {
    StreamKey {
        plugin,
        direction: Direction::Inbound,
    }
}
async fn append_event(
    journal: &SqliteJournal,
    input: Event,
    run: Option<RunId>,
) -> Result<(), Failure> {
    journal
        .append(
            inbound(input.plugin),
            Payload::Event {
                event: input.event,
                run,
                value: input.value,
            },
        )
        .await
        .map_err(|_| Failure::Journal)?;
    Ok(())
}

fn bindings_match(ports: &Ports, values: &Bindings) -> bool {
    bounded(values)
        && ports.len() == values.len()
        && ports
            .iter()
            .all(|(k, t)| values.get(k).is_some_and(|v| value_matches_type(v, t)))
}

fn bounded(value: &impl Serialize) -> bool {
    Budget(MAX_VALUE_BYTES).take(value)
}

/// Count JSON bytes without allocating a second copy of potentially large data.
struct Budget(usize);
impl Budget {
    fn take(&mut self, value: &impl Serialize) -> bool {
        let mut probe = Self(self.0);
        if serde_json::to_writer(&mut probe, value).is_err() {
            return false;
        }
        self.0 = probe.0;
        true
    }
}
impl io::Write for Budget {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(buf.len())
            .ok_or_else(|| io::Error::other("trial byte limit"))?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct BoundedThink(ThinkMode);
impl Think for BoundedThink {
    fn agent(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move {
            if let ThinkMode::GraphPreview { case } = self.0
                && let Type::Sum(variants) = &request.spec.response
                && let Some((variant, schema)) = variants.iter().nth(case % variants.len().max(1))
            {
                return Ok(Value::Sum {
                    variant: variant.clone(),
                    payload: schema.as_ref().map(sample).transpose()?.map(Box::new),
                });
            }
            self.think(request).await
        })
    }

    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move {
            let value = self.0.think(request).await?;
            if !bounded(&value) {
                return Err("trial Think output is too large".into());
            }
            Ok(value)
        })
    }
}

struct SandboxSemantics {
    catalog: ComponentCatalog,
    reader: MemoryReader,
}
impl Semantics for SandboxSemantics {
    fn validate_flow(
        &self,
        _: &Flow,
        _: &BTreeMap<String, PluginRegistration>,
    ) -> Result<(), String> {
        Ok(())
    }
    fn validate_value(&self, schema: &Type, value: &Value) -> Result<(), String> {
        (bounded(value) && value_matches_type(value, schema))
            .then_some(())
            .ok_or_else(|| "invalid or oversized typed value".into())
    }
    fn slot_schema(&self, id: &SlotTypeId) -> Result<Type, SlotLookupError> {
        self.catalog
            .slot_schema(id)
            .map_err(|e| SlotLookupError::Invalid(e.to_string()))
    }
    fn resolve_slot(
        &self,
        entity: &EntityId,
        selector: &SlotSelector,
    ) -> Result<Option<(SlotName, Slot)>, SlotLookupError> {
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
    fn timer_deadline(&self, now: i64, delay: &DurationValue) -> Result<i64, String> {
        now.checked_add(timer_delay_ms(delay)?)
            .ok_or_else(|| "timer overflow".into())
    }
    fn freeze_for_approval(
        &self,
        _: &NodeRegistration,
        inputs: &Bindings,
    ) -> Result<Bindings, String> {
        // This is a preview of attempted bindings, never a production freeze.
        Ok(inputs.clone())
    }
    fn freeze_slot_command(
        &self,
        _: &NodeRegistration,
        inputs: &Bindings,
        _: &[CheckedSlot],
    ) -> Result<Bindings, String> {
        // Only simulations can consume these inputs. Slots still must resolve
        // in the isolated memory before the executor reaches this point.
        Ok(inputs.clone())
    }
}
