use std::sync::Arc;

use cynosure_contract::{
    ContractFuture,
    think::{Think, ThinkRequest},
    types::Value,
};
use cynosure_memory_store::MemoryReader;
use serde_json::json;

use crate::{ModelStep, Step, ThinkError, ToolMode, ToolResult, audit::Audit, model, schema};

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

    async fn run(&self, request: ThinkRequest) -> Result<Value, ThinkError> {
        if !schema::bindings_match(&request.spec.inputs, &request.inputs) {
            return Err(ThinkError::InvalidInputs);
        }
        schema::response(&request.spec.response)?;
        let mut history = Vec::new();
        let mut context = crate::ModelContext::default();
        let mut attempt = None;
        for step in 1..=self.max_steps {
            let mode = if step == self.max_steps {
                ToolMode::FinalOnly
            } else {
                ToolMode::Allow
            };
            match self
                .model
                .step_with_context(&request, &history, mode, &mut context)
                .await?
            {
                Step::Final(value) => {
                    return schema::matches_type(&request.spec.response, &value, 0)
                        .then_some(value)
                        .ok_or(ThinkError::SchemaMismatch);
                }
                Step::Calls(_) if mode == ToolMode::FinalOnly => return Err(ThinkError::StepLimit),
                Step::Calls(calls) => {
                    model::validate_calls(&calls)?;
                    let reader = self.reader.clone();
                    let audit = self.audit.clone();
                    let invocation = request.invocation.clone();
                    let (attempt_id, turn) = tokio::task::spawn_blocking(move || {
                        let attempt_id = match attempt {
                            Some(id) => id,
                            None => audit.attempt()?,
                        };
                        let turn = calls
                            .into_iter()
                            .enumerate()
                            .map(|(index, call)| {
                                let seq = audit.start(
                                    &invocation,
                                    &attempt_id,
                                    step,
                                    index as u32 + 1,
                                    call.tool.name(),
                                )?;
                                let result = call.tool.read(&reader);
                                audit.finish(seq, result.is_ok())?;
                                let output = match result {
                                    Ok(value) => json!({"ok": true, "result": value}),
                                    Err(error) => json!({"ok": false, "error": error.to_string()}),
                                };
                                Ok(ToolResult { call, output })
                            })
                            .collect::<Result<Vec<_>, ThinkError>>()?;
                        Ok::<_, ThinkError>((attempt_id, turn))
                    })
                    .await
                    .map_err(|_| ThinkError::ToolWorker)??;
                    attempt = Some(attempt_id);
                    history.push(turn);
                }
            }
        }
        Err(ThinkError::StepLimit)
    }
}

impl Think for MemoryThink {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move { Ok(self.run(request).await?) })
    }
}
