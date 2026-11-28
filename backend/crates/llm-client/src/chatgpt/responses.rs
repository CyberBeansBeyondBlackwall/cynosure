//! Request items and SSE event names adapted from nefor's ChatGPT Responses
//! provider. See LICENSE-nefor-MIT and README.

use cynosure_contract::{
    think::{ThinkRequest, ThinkUsage},
    types::Type,
};
use std::collections::HashSet;

use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::{
    ModelContext, Step, ThinkError, ToolCall, ToolMode, ToolTurn,
    model::{self, ToolReplyIssue},
    schema, sse, tools,
};

pub(super) fn request(
    model: &str,
    reasoning_effort: Option<&str>,
    request: &ThinkRequest,
    history: &[ToolTurn],
    mode: ToolMode,
    context: &crate::ModelContext,
) -> Result<Json, ThinkError> {
    let schema = schema::response(&request.spec.response)?;
    if !schema::bindings_match(&request.spec.inputs, &request.inputs) {
        return Err(ThinkError::InvalidInputs);
    }
    let user = json!({"task": request.spec.task, "inputs": request.inputs});
    let mut input = vec![
        json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": user.to_string()}]}),
    ];
    for (index, turn) in history.iter().enumerate() {
        if let Some(items) = context.responses.get(index) {
            input.extend(items.iter().cloned());
        } else {
            input.extend(turn.iter().map(|result| json!({
                "type": "function_call", "call_id": result.call.id, "name": result.call.tool.name(),
                "arguments": json!(result.call.tool)["arguments"].to_string(),
            })));
        }
        input.extend(turn.iter().map(|result| json!({
            "type": "function_call_output", "call_id": result.call.id, "output": result.output.to_string(),
        })));
    }
    input.extend(context.rejected_items.iter().cloned());
    let tools: Vec<_> = if mode == ToolMode::Allow {
        tools::definitions(context.mail, context.history, context.edit)
            .into_iter()
            .map(|mut tool| {
                let mut function = tool["function"].take();
                function["type"] = json!("function");
                // Some typed argument fields accept arbitrary Cynosure data.
                // Validate locally rather than imposing the strict API subset.
                function["strict"] = json!(false);
                function
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut instructions = if mode == ToolMode::Allow || !history.is_empty() {
        tools::instructions(context.edit)
    } else {
        "Return the final answer in the requested result schema."
    }
    .to_owned();
    if let Some(identity) = crate::wire::assistant_identity(request) {
        instructions.push('\n');
        instructions.push_str(&identity);
    }
    let mut body = json!({
        "model": model,
        "instructions": instructions,
        "input": input,
        "stream": true, "store": false,
        "include": ["reasoning.encrypted_content"],
        "parallel_tool_calls": true,
        "tools": tools, "tool_choice": "auto",
        "text": {"format": {"type": "json_schema", "name": "cynosure_think", "strict": true, "schema": schema}},
    });
    // The step's own effort outranks the client default.
    if let Some(effort) = request.spec.effort.map(|e| e.as_str()).or(reasoning_effort) {
        body["reasoning"] = json!({"effort": effort});
    }
    Ok(body)
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Event {
    #[serde(rename = "response.output_item.done")]
    Item { item: Json },
    #[serde(rename = "response.completed")]
    Completed { response: Completed },
    #[serde(rename = "response.incomplete")]
    Incomplete,
    #[serde(rename = "error", alias = "response.failed")]
    Failed,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Completed {
    status: Option<String>,
    #[serde(default)]
    output: Vec<Json>,
    // Kept loose: a usage shape we do not know must not fail the reply.
    #[serde(default)]
    usage: Json,
}

fn usage(usage: &Json) -> Option<ThinkUsage> {
    Some(ThinkUsage {
        input_tokens: usage["input_tokens"].as_u64()?,
        output_tokens: usage["output_tokens"].as_u64()?,
        reasoning_tokens: usage["output_tokens_details"]["reasoning_tokens"].as_u64(),
    })
}

#[cfg(test)]
pub(super) fn completed(rest: &[u8]) -> Result<Vec<Json>, ThinkError> {
    Ok(completed_with_usage(rest)?.0)
}

/// Output items and the usage the terminal event reports, if it does.
pub(super) fn completed_with_usage(
    mut rest: &[u8],
) -> Result<(Vec<Json>, Option<ThinkUsage>), ThinkError> {
    let mut reported = None;
    rest = rest.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(rest);
    let mut items = Vec::new();
    let mut completed = false;
    let mut sentinel = false;
    while let Some((end, separator)) = sse::find_frame_end(rest) {
        let frame = std::str::from_utf8(&rest[..end]).map_err(|_| ThinkError::InvalidResponse)?;
        rest = &rest[end + separator..];
        let Some(payload) = sse::parse_frame(frame) else {
            continue;
        };
        if payload == "[DONE]" && completed && !sentinel {
            sentinel = true;
            continue;
        }
        if completed {
            return Err(ThinkError::InvalidResponse);
        }
        let event = serde_json::from_str(&payload).map_err(|_| ThinkError::InvalidResponse)?;
        match event {
            Event::Other => {}
            Event::Item { item } => items.push(item),
            Event::Failed => return Err(ThinkError::ProviderError),
            Event::Incomplete => return Err(ThinkError::Incomplete),
            Event::Completed { response } => {
                if response.status.is_some_and(|status| status != "completed") {
                    return Err(ThinkError::Incomplete);
                }
                reported = usage(&response.usage);
                if !response.output.is_empty() {
                    // Terminal output is in input replay order. Some Codex
                    // streams omit it and carry the items only in done events.
                    items = response.output;
                }
                completed = true;
            }
        }
    }
    if !completed || !rest.iter().all(u8::is_ascii_whitespace) {
        return Err(ThinkError::Incomplete);
    }
    Ok((items, reported))
}

// Check the entire turn's identities and capabilities before considering
// correction. A bad argument in one call must not hide a trust failure in a
// sibling. Use the same argument decoder and limits as normal execution.
pub(super) fn inspect_tool_reply(
    items: &[Json],
    mode: ToolMode,
    context: &mut ModelContext,
) -> Result<(), ThinkError> {
    use ToolReplyIssue::*;
    let reject = |context: &mut ModelContext, issue| {
        context.tool_issue = Some(issue);
        Err(ThinkError::InvalidToolCall)
    };
    let calls: Vec<_> = items
        .iter()
        .filter(|item| item["type"] == "function_call")
        .collect();
    if calls.is_empty() {
        return Ok(());
    }
    if mode == ToolMode::FinalOnly {
        return Err(ThinkError::StepLimit);
    }
    for item in items {
        match item["type"].as_str() {
            Some("reasoning" | "function_call") => {}
            Some("message") if item["role"] == "assistant" => {
                // Preserve valid assistant commentary alongside calls. A
                // refusal or malformed content must not reach the retry path.
                append_message(item, &mut String::new())?;
            }
            _ => return reject(context, Framing),
        }
    }
    let advertised = tools::definitions(context.mail, context.history, context.edit);
    let mut ids: HashSet<_> = context
        .responses
        .iter()
        .flatten()
        .chain(&context.rejected_items)
        .filter(|item| item["type"] == "function_call")
        .filter_map(|item| item["call_id"].as_str())
        .collect();
    for call in &calls {
        let Some(id) = call["call_id"].as_str() else {
            return reject(context, Correlation);
        };
        if id.is_empty()
            || id.len() > model::MAX_CALL_ID_BYTES
            || !id.bytes().all(|b| b.is_ascii_graphic())
            || !ids.insert(id)
        {
            return reject(context, Correlation);
        }
        let Some(name) = call["name"].as_str() else {
            return reject(context, Framing);
        };
        if !advertised
            .iter()
            .any(|tool| tool["function"]["name"] == name)
        {
            return reject(context, Unadvertised);
        }
        if !call["arguments"].is_string() {
            return reject(context, Framing);
        }
    }

    let batch_issue = if calls.len() > model::MAX_CALLS {
        Some(BatchSize)
    } else {
        None
    };
    let mut argument_issue = None;
    // Cap the exceptional transcript independently of the execution cap. For
    // a very large batch, oversized arguments or broken JSON, ask for a fresh
    // batch without replaying the rejected response as provider input.
    let mut can_replay = calls.len() <= 2 * model::MAX_CALLS;
    for call in &calls {
        let args = call["arguments"].as_str().expect("checked call framing");
        let name = call["name"].as_str().expect("checked call framing");
        let issue = if args.len() > tools::MAX_ARGUMENT_BYTES {
            can_replay = false;
            Some(ArgumentSize)
        } else {
            match tools::decode(name, args) {
                Err(_) => {
                    can_replay &=
                        serde_json::from_str::<Json>(args).is_ok_and(|args| args.is_object());
                    Some(ArgumentSchema)
                }
                Ok(tool) if tool.validate().is_err() => Some(ArgumentLimits),
                Ok(_) => None,
            }
        };
        argument_issue = argument_issue.or(issue);
    }
    let Some(issue) = batch_issue.or(argument_issue) else {
        return Ok(());
    };
    if context.tool_correction
        && can_replay
        && tools::bounded(&items, 2 * model::MAX_CALLS * tools::MAX_ARGUMENT_BYTES).is_ok()
    {
        context.rejected_items.extend_from_slice(items);
        let error = json!({"ok":false,"error":{
            "code": issue.code(),
            "message": "No calls in this batch ran. Send a new batch of at most eight advertised tools with schema-valid arguments within limits."
        }}).to_string();
        context.rejected_items.extend(calls.into_iter().map(|call| {
            json!({
                "type": "function_call_output", "call_id": call["call_id"], "output": error,
            })
        }));
    }
    reject(context, issue)
}

pub(super) fn decode(ty: &Type, items: &[Json], mode: ToolMode) -> Result<Step, ThinkError> {
    let mut calls = Vec::new();
    let mut text = String::new();
    let mut messages = 0;
    for item in items {
        match item["type"].as_str() {
            Some("reasoning") => {}
            Some("function_call") => {
                if calls.len() == model::MAX_CALLS {
                    return Err(ThinkError::InvalidToolCall);
                }
                let field = |name: &str| item[name].as_str().ok_or(ThinkError::InvalidToolCall);
                calls.push(ToolCall {
                    id: field("call_id")?.to_owned(),
                    tool: tools::decode(field("name")?, field("arguments")?)?,
                });
            }
            Some("message") if item["role"] == "assistant" => {
                messages += 1;
                append_message(item, &mut text)?;
            }
            _ => return Err(ThinkError::InvalidResponse),
        }
    }
    if !calls.is_empty() {
        if mode == ToolMode::FinalOnly {
            return Err(ThinkError::StepLimit);
        }
        model::validate_calls(&calls)?;
        return Ok(Step::Calls(calls));
    }
    if messages != 1 || text.is_empty() {
        return Err(ThinkError::InvalidResponse);
    }
    Ok(Step::Final(schema::decode(ty, &text)?))
}

fn append_message(item: &Json, text: &mut String) -> Result<(), ThinkError> {
    for part in item["content"]
        .as_array()
        .ok_or(ThinkError::InvalidResponse)?
    {
        match part["type"].as_str() {
            Some("refusal") => return Err(ThinkError::Refused),
            Some("output_text") => {
                text.push_str(part["text"].as_str().ok_or(ThinkError::InvalidResponse)?)
            }
            _ => return Err(ThinkError::InvalidResponse),
        }
    }
    Ok(())
}
