use std::{sync::Arc, time::Instant};

use cynosure_contract::{
    ContractFuture,
    think::{Think, ThinkRequest},
    types::Value,
};
use cynosure_memory_store::MemoryReader;
use serde_json::json;

use crate::{
    Evidence, MailDecisionQuery, MemoryTool, ModelStep, ObservedOptions, ObservedResult, Step,
    ThinkError, ToolCall, ToolEvidence, ToolMode, ToolResult, TurnMetrics, audit::Audit, model,
    schema, tools,
};

#[derive(Default)]
struct Observations {
    evidence: Vec<ToolEvidence>,
    turns: Vec<TurnMetrics>,
}

/// Bounded, read-only memory retrieval followed by a validated answer.
/// Construct per user in trusted host code; no storage handle is given to the model.
pub struct MemoryThink {
    model: Arc<dyn ModelStep>,
    reader: MemoryReader,
    audit: Arc<Audit>,
    max_steps: u32,
}

impl MemoryThink {
    /// Memory reads and the audit use the same user database, selected by `reader`.
    /// The final model turn is reserved for an answer, not tool execution.
    pub fn open(
        model: Arc<dyn ModelStep>,
        reader: MemoryReader,
        max_steps: u32,
    ) -> Result<Self, ThinkError> {
        if !(1..=16).contains(&max_steps) {
            return Err(ThinkError::InvalidStepBudget);
        }
        let path = reader.database_path().map_err(|_| ThinkError::Audit)?;
        Ok(Self {
            model,
            reader,
            audit: Arc::new(Audit::open(&path)?),
            max_steps,
        })
    }

    /// Run the normal MemoryThink loop with invocation-local evidence and metrics.
    /// Even if the final answer fails to decode, completed reads and attempted
    /// model turns remain available to the host.
    pub async fn run_observed(
        &self,
        request: ThinkRequest,
        options: ObservedOptions,
    ) -> ObservedResult {
        let mut observations = Observations::default();
        let result = self.run(request, options, Some(&mut observations)).await;
        ObservedResult {
            result,
            evidence: observations.evidence,
            turns: observations.turns,
        }
    }

    async fn run(
        &self,
        request: ThinkRequest,
        options: ObservedOptions,
        mut observations: Option<&mut Observations>,
    ) -> Result<Value, ThinkError> {
        if !schema::bindings_match(&request.spec.inputs, &request.inputs) {
            return Err(ThinkError::InvalidInputs);
        }
        schema::response(&request.spec.response)?;
        let mut history = Vec::new();
        let mut context = crate::ModelContext {
            mail: options.find_open_mail_decisions.is_some(),
            observe: observations.is_some(),
            ..Default::default()
        };
        let mut attempt = None;
        for step in 1..=self.max_steps {
            let mode = if step == self.max_steps {
                ToolMode::FinalOnly
            } else {
                ToolMode::Allow
            };
            context.usage = None;
            let started = context.observe.then(Instant::now);
            let reply = self
                .model
                .step_with_context(&request, &history, mode, &mut context)
                .await;
            if let (Some(observations), Some(started)) = (&mut observations, started) {
                observations.turns.push(TurnMetrics {
                    step,
                    usage: context.usage,
                    wall_time: started.elapsed(),
                });
            }
            match reply? {
                Step::Final(value) => {
                    return schema::matches_type(&request.spec.response, &value, 0)
                        .then_some(value)
                        .ok_or(ThinkError::SchemaMismatch);
                }
                Step::Calls(_) if mode == ToolMode::FinalOnly => return Err(ThinkError::StepLimit),
                Step::Calls(calls) => {
                    model::validate_calls(&calls)?;
                    if !context.mail
                        && calls.iter().any(|call| {
                            matches!(call.tool, MemoryTool::FindOpenMailDecisions { .. })
                        })
                    {
                        return Err(ThinkError::InvalidToolCall);
                    }
                    let attempt_id = match &attempt {
                        Some(id) => Arc::clone(id),
                        None => {
                            let audit = Arc::clone(&self.audit);
                            let id = Arc::new(blocking(move || audit.attempt()).await?);
                            attempt = Some(Arc::clone(&id));
                            id
                        }
                    };
                    let mut turn = Vec::with_capacity(calls.len());
                    for (index, call) in calls.into_iter().enumerate() {
                        let position = index as u32 + 1;
                        let audit = Arc::clone(&self.audit);
                        let invocation = request.invocation.clone();
                        let attempt_id = Arc::clone(&attempt_id);
                        let name = call.tool.name();
                        let start =
                            move || audit.start(&invocation, &attempt_id, step, position, name);
                        let (result, data) =
                            self.execute(call, start, &options, context.observe).await?;
                        if let (Some(data), Some(observations)) = (data, &mut observations) {
                            observations.evidence.push(ToolEvidence {
                                step,
                                call: position,
                                data,
                            });
                        }
                        turn.push(result);
                    }
                    history.push(turn);
                }
            }
        }
        Err(ThinkError::StepLimit)
    }

    async fn execute(
        &self,
        call: ToolCall,
        start: impl FnOnce() -> Result<i64, ThinkError> + Send + 'static,
        options: &ObservedOptions,
        observe: bool,
    ) -> Result<(ToolResult, Option<Evidence>), ThinkError> {
        let audit = Arc::clone(&self.audit);
        let (call, result, evidence) = match &call.tool {
            MemoryTool::FindOpenMailDecisions {
                query,
                cursor,
                limit,
            } => {
                let lookup = options
                    .find_open_mail_decisions
                    .as_ref()
                    .ok_or(ThinkError::InvalidToolCall)?;
                let request = MailDecisionQuery {
                    query: query.clone(),
                    cursor: cursor.clone(),
                    limit: *limit,
                };
                let seq = blocking(start).await?;
                let page = lookup(request)
                    .await
                    .map_err(|_| ThinkError::MemoryRead)
                    .and_then(|page| {
                        if page.decisions.len() > *limit as usize
                            || page
                                .decisions
                                .iter()
                                .any(|decision| decision.authority_ref.is_empty())
                        {
                            return Err(ThinkError::MemoryRead);
                        }
                        tools::bounded(&page, tools::MAX_RESULT_BYTES)
                            .map_err(|_| ThinkError::MemoryResultTooLarge)?;
                        Ok(page)
                    });
                let ok = page.is_ok();
                blocking(move || audit.finish(seq, ok)).await?;
                match page {
                    Ok(page) => (
                        call,
                        Ok(json!(&page)),
                        Some(Evidence::OpenMailDecisions(page)),
                    ),
                    Err(error) => (call, Err(error), None),
                }
            }
            _ => {
                let reader = self.reader.clone();
                blocking(move || {
                    let seq = start()?;
                    let result = call.tool.read(&reader);
                    audit.finish(seq, result.is_ok())?;
                    let evidence = if observe {
                        result
                            .as_ref()
                            .ok()
                            .map(|value| Evidence::memory(&call.tool, value))
                    } else {
                        None
                    };
                    Ok((call, result, evidence))
                })
                .await?
            }
        };
        let output = match result {
            Ok(value) => json!({"ok": true, "result": value}),
            Err(error) => json!({"ok": false, "error": error.to_string()}),
        };
        Ok((ToolResult { call, output }, evidence))
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, ThinkError> + Send + 'static,
) -> Result<T, ThinkError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| ThinkError::ToolWorker)?
}

impl Think for MemoryThink {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move { Ok(self.run(request, ObservedOptions::default(), None).await?) })
    }
}
