use std::{sync::Arc, time::Instant};

use cynosure_contract::{
    ContractFuture,
    think::{ChatAnswer, Think, ThinkRequest},
    types::Value,
};
use cynosure_memory_store::MemoryReader;
use serde_json::json;

use crate::{
    Evidence, FinalRejection, MailDecisionQuery, MemoryTool, ModelStep, ObservedIssue,
    ObservedOptions, ObservedResult, ResearchStage, Step, ThinkError, ToolCall, ToolEvidence,
    ToolMode, ToolResult, TurnMetrics, audit::Audit, model, schema, tools,
};

#[derive(Default)]
struct Observations {
    evidence: Vec<ToolEvidence>,
    turns: Vec<TurnMetrics>,
    issues: Vec<ObservedIssue>,
    stage: ResearchStage,
    tool_calls: u32,
}

type FinalCheck<'a> = dyn FnMut(&Value, &[ToolEvidence]) -> Result<(), FinalRejection> + Send + 'a;

impl Observations {
    fn issue(&mut self, error: &ThinkError, code: &'static str, retried: bool) {
        self.issues.push(ObservedIssue {
            step: self.turns.last().map_or(0, |turn| turn.step),
            stage: self.stage,
            code,
            http_status: match error {
                ThinkError::HttpStatus(status) | ThinkError::AuthStatus(status) => Some(*status),
                _ => None,
            },
            retried,
        });
    }

    fn finish(mut self, result: Result<Value, ThinkError>) -> ObservedResult {
        if let Err(error) = &result
            && self.issues.last().is_none_or(|issue| issue.retried)
        {
            self.issue(error, error.code(), false);
        }
        ObservedResult {
            result,
            evidence: self.evidence,
            turns: self.turns,
            issues: self.issues,
            tool_calls: self.tool_calls,
        }
    }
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
        let result = self
            .run(request, options, Some(&mut observations), None, false)
            .await;
        observations.finish(result.and_then(reply_only))
    }

    /// Opt-in recovery for uncommitted, read-only research. Retries reuse the
    /// same invocation and completed tool history; they do not rerun reads.
    /// At most four extra turns: one transient retry, one mail tool correction,
    /// one schema correction and one host-evidence correction. Final-answer corrections are output-only.
    pub async fn run_observed_recovering(
        &self,
        request: ThinkRequest,
        options: ObservedOptions,
        mut check: impl FnMut(&Value, &[ToolEvidence]) -> Result<(), FinalRejection> + Send,
    ) -> ObservedResult {
        let mut observations = Observations::default();
        let result = self
            .run(
                request,
                options,
                Some(&mut observations),
                Some(&mut check),
                false,
            )
            .await;
        observations.finish(result.and_then(reply_only))
    }

    async fn run(
        &self,
        mut request: ThinkRequest,
        options: ObservedOptions,
        mut observations: Option<&mut Observations>,
        mut check: Option<&mut FinalCheck<'_>>,
        edit: bool,
    ) -> Result<ChatAnswer, ThinkError> {
        if !schema::bindings_match(&request.spec.inputs, &request.inputs) {
            return Err(ThinkError::InvalidInputs);
        }
        schema::response(&request.spec.response)?;
        let mut history = Vec::new();
        let mut context = crate::ModelContext {
            mail: options.find_open_mail_decisions.is_some(),
            edit,
            history: options.history,
            observe: observations.is_some(),
            ..Default::default()
        };
        // Checked research with host tools may correct one rejected tool batch.
        context.inspect_tool_reply = check.is_some() && (context.mail || context.history);
        context.tool_correction = context.inspect_tool_reply;
        let mut attempt = None;
        let mut step = 0;
        let mut transport_retry = check.is_some();
        let mut schema_correction = check.is_some();
        let mut host_correction = check.is_some();
        let mut final_repair = false;
        // Completed tool rounds consume the ordinary step budget. Retry turns
        // have distinct ordinals and never buy additional tool rounds.
        while history.len() < self.max_steps as usize {
            step += 1;
            let mode = if final_repair || history.len() + 1 == self.max_steps as usize {
                ToolMode::FinalOnly
            } else {
                ToolMode::Allow
            };
            let response_count = context.responses.len();
            context.usage = None;
            context.tool_issue = None;
            context.stage = ResearchStage::ModelTurn;
            let started = context.observe.then(Instant::now);
            let reply = self
                .model
                .step_with_context(&request, &history, mode, &mut context)
                .await;
            if let (Some(o), Some(started)) = (&mut observations, started) {
                o.stage = context.stage;
                o.turns.push(TurnMetrics {
                    step,
                    usage: context.usage,
                    wall_time: started.elapsed(),
                });
            }
            let reply = reply.and_then(|step| {
                if let Step::Final(value) = &step
                    && let Err(error) = schema::validate_value(&request.spec.response, value)
                {
                    if let Some(o) = &mut observations {
                        o.stage = ResearchStage::FinalSchema;
                    }
                    return Err(error);
                }
                Ok(step)
            });
            let mut reject = None;
            if let (Ok(Step::Final(value)), Some(o), Some(check)) =
                (&reply, &mut observations, &mut check)
            {
                o.stage = ResearchStage::HostValidation;
                reject = check(value, &o.evidence).err();
            }
            if let Some(reject) = reject {
                let retried = host_correction && reject.feedback.is_some();
                if let Some(o) = &mut observations {
                    o.issue(&ThinkError::FinalRejected, reject.code, retried);
                }
                if retried {
                    host_correction = false;
                    final_repair = true;
                    request
                        .spec
                        .task
                        .push_str(&reject.feedback.expect("feedback for a repair"));
                    context.responses.truncate(response_count);
                    continue;
                }
                return Err(ThinkError::FinalRejected);
            }
            match reply {
                Err(error) => {
                    if error.is_schema_mismatch()
                        && let Some(o) = &mut observations
                    {
                        o.stage = ResearchStage::FinalSchema;
                    }
                    let transient = matches!(
                        error,
                        ThinkError::Timeout
                            | ThinkError::Transport
                            | ThinkError::Incomplete
                            | ThinkError::HttpStatus(408 | 429 | 500 | 502 | 503 | 504)
                    );
                    let tool_issue = context.tool_issue.take();
                    let retried = if matches!(error, ThinkError::InvalidToolCall)
                        && mode == ToolMode::Allow
                        && context.tool_correction
                        && tool_issue.is_some_and(model::ToolReplyIssue::correctable)
                    {
                        context.tool_correction = false;
                        if context.rejected_items.is_empty() {
                            request.spec.task.push_str(concat!(
                                "\nThe previous tool batch was rejected before any of its calls ran. ",
                                "Send a fresh batch of at most eight advertised read tools with schema-valid, bounded arguments, ",
                                "or return a result grounded in the evidence already available."
                            ));
                        }
                        true
                    } else if transient && transport_retry {
                        transport_retry = false;
                        true
                    } else if error.is_schema_mismatch() && schema_correction {
                        schema_correction = false;
                        final_repair = true;
                        use std::fmt::Write as _;
                        if matches!(error, ThinkError::SchemaMismatch) {
                            request.spec.task.push_str("\nThe previous answer did not match the required result schema at /result: expected a readable structured result.");
                        } else {
                            let _ = write!(request.spec.task, "\nSubmission rejected: {error}.");
                        }
                        request.spec.task.push_str(" Return one corrected structured result using only the evidence already available.");
                        true
                    } else {
                        false
                    };
                    if let Some(o) = &mut observations {
                        o.issue(
                            &error,
                            tool_issue.map_or(error.code(), model::ToolReplyIssue::code),
                            retried,
                        );
                    }
                    if retried {
                        context.responses.truncate(response_count);
                        if transient {
                            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                        }
                        continue;
                    }
                    return Err(error);
                }
                Ok(Step::Final(value)) => return Ok(ChatAnswer::Reply(value)),
                Ok(Step::Calls(_)) if mode == ToolMode::FinalOnly => {
                    return Err(ThinkError::StepLimit);
                }
                Ok(Step::Calls(calls)) => {
                    if let Some(o) = &mut observations {
                        o.stage = ResearchStage::ToolBatch;
                    }
                    model::validate_calls(&calls)?;
                    if calls
                        .iter()
                        .any(|call| matches!(&call.tool, MemoryTool::EditMemory(_)))
                    {
                        if edit
                            && let [
                                ToolCall {
                                    tool: MemoryTool::EditMemory(edit),
                                    ..
                                },
                            ] = calls.as_slice()
                        {
                            return Ok(ChatAnswer::Edit(edit.clone()));
                        }
                        return Err(ThinkError::InvalidToolCall);
                    }
                    if calls.iter().any(|call| match call.tool {
                        MemoryTool::FindOpenMailDecisions { .. } => !context.mail,
                        MemoryTool::History { .. } => !context.history,
                        _ => false,
                    }) {
                        return Err(ThinkError::InvalidToolCall);
                    }
                    if let Some(o) = &mut observations {
                        o.stage = ResearchStage::ToolExecution;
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
                        if let Some(o) = &mut observations {
                            o.tool_calls += 1;
                        }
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
                        if page.decisions.len() + page.tasks.len() > *limit as usize
                            || page.tasks.iter().any(|task| task.task_ref.is_empty())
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

fn reply_only(answer: ChatAnswer) -> Result<Value, ThinkError> {
    match answer {
        ChatAnswer::Reply(value) => Ok(value),
        ChatAnswer::Edit(_) => Err(ThinkError::InvalidToolCall),
    }
}

impl Think for MemoryThink {
    fn chat(&self, request: ThinkRequest) -> ContractFuture<'_, ChatAnswer> {
        Box::pin(async move {
            Ok(self
                .run(request, ObservedOptions::default(), None, None, true)
                .await?)
        })
    }

    fn agent(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move {
            Ok(self
                .run_observed_recovering(
                    request,
                    ObservedOptions {
                        history: true,
                        ..Default::default()
                    },
                    |_, _| Ok(()),
                )
                .await
                .result?)
        })
    }

    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move {
            Ok(reply_only(
                self.run(request, ObservedOptions::default(), None, None, false)
                    .await?,
            )?)
        })
    }
}
