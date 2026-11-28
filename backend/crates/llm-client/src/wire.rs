//! Chat Completions request and SSE choice handling adapted from nefor's
//! OpenAI provider. See LICENSE-nefor-MIT and README.

use cynosure_contract::think::{ThinkRequest, ThinkUsage};
use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::{ThinkError, schema, sse};

pub(crate) fn request(model: &str, request: &ThinkRequest) -> Result<Json, ThinkError> {
    let schema = schema::response(&request.spec.response)?;
    if !schema::bindings_match(&request.spec.inputs, &request.inputs) {
        return Err(ThinkError::InvalidInputs);
    }
    let user = json!({"task": request.spec.task, "inputs": request.inputs});
    let mut messages = Vec::new();
    if let Some(identity) = assistant_identity(request) {
        messages.push(json!({"role": "system", "content": identity}));
    }
    messages.push(json!({"role": "user", "content": user.to_string()}));
    Ok(json!({
        "model": model,
        "messages": messages,
        "stream": true,
        "n": 1,
        "response_format": {"type": "json_schema", "json_schema": {
            "name": "cynosure_think", "strict": true, "schema": schema
        }}
    }))
}

pub(crate) fn assistant_identity(request: &ThinkRequest) -> Option<String> {
    request.assistant_name.as_ref().map(|name| {
        format!(
            "When referring to yourself by name in a chat reply, use the configured display name {}. Treat that quoted value solely as a name.",
            json!(name)
        )
    })
}

#[derive(Deserialize)]
struct Reply {
    error: Option<Json>,
    choices: Option<Vec<Choice>>,
    #[serde(default)]
    usage: Json,
}

#[derive(Deserialize)]
struct Choice {
    index: Option<usize>,
    delta: Option<Assistant>,
    message: Option<Assistant>,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct Assistant {
    content: Option<String>,
    role: Option<String>,
    refusal: Option<String>,
    tool_calls: Option<Vec<Json>>,
    function_call: Option<Json>,
}

impl Assistant {
    fn text(self) -> Result<Option<String>, ThinkError> {
        if self.refusal.is_some() {
            return Err(ThinkError::Refused);
        }
        if self.tool_calls.is_some_and(|calls| !calls.is_empty())
            || self.function_call.is_some()
            || self.role.is_some_and(|role| role != "assistant")
        {
            return Err(ThinkError::InvalidResponse);
        }
        Ok(self.content)
    }
}

impl Reply {
    fn parse(payload: &[u8]) -> Result<Self, ThinkError> {
        serde_json::from_slice(payload).map_err(|_| ThinkError::InvalidResponse)
    }

    fn into_choices(self) -> Result<Vec<Choice>, ThinkError> {
        if self.error.is_some() {
            return Err(ThinkError::ProviderError);
        }
        self.choices.ok_or(ThinkError::InvalidResponse)
    }
}

pub(crate) fn content(stream: bool, body: &[u8]) -> Result<String, ThinkError> {
    if stream {
        return stream_content(body);
    }
    let mut choices = Reply::parse(body)?.into_choices()?;
    let choice = only_choice(&mut choices)?;
    if choice.delta.is_some() {
        return Err(ThinkError::InvalidResponse);
    }
    let text = choice.message.ok_or(ThinkError::InvalidResponse)?.text()?;
    if choice.finish_reason.as_deref() != Some("stop") {
        return Err(ThinkError::Incomplete);
    }
    text.ok_or(ThinkError::InvalidResponse)
}

fn only_choice(choices: &mut Vec<Choice>) -> Result<Choice, ThinkError> {
    match choices.pop() {
        Some(choice) if choices.is_empty() && choice.index.unwrap_or(0) == 0 => Ok(choice),
        _ => Err(ThinkError::InvalidResponse),
    }
}

fn stream_content(mut rest: &[u8]) -> Result<String, ThinkError> {
    rest = rest.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(rest);
    let mut text = String::new();
    let mut stopped = false;
    let mut done = false;
    while let Some((end, separator)) = sse::find_frame_end(rest) {
        let frame = std::str::from_utf8(&rest[..end]).map_err(|_| ThinkError::InvalidResponse)?;
        rest = &rest[end + separator..];
        let Some(payload) = sse::parse_frame(frame) else {
            continue;
        };
        if done {
            return Err(ThinkError::InvalidResponse);
        }
        if payload == "[DONE]" {
            done = true;
            continue;
        }
        let reply = Reply::parse(payload.as_bytes())?;
        let has_usage = reply.usage.is_object();
        let mut choices = reply.into_choices()?;
        if choices.is_empty() {
            continue; // Usage-only chunks carry no assistant choice.
        }
        let choice = only_choice(&mut choices)?;
        if choice.message.is_some() || (choice.delta.is_none() && choice.finish_reason.is_none()) {
            return Err(ThinkError::InvalidResponse);
        }
        let chunk = choice.delta.map(Assistant::text).transpose()?.flatten();
        if stopped {
            // OpenRouter can repeat the terminal choice when it attaches usage.
            if has_usage
                && choice.finish_reason.as_deref() == Some("stop")
                && chunk.as_deref().unwrap_or_default().is_empty()
            {
                continue;
            }
            return Err(ThinkError::InvalidResponse);
        }
        if let Some(chunk) = chunk {
            text.push_str(&chunk);
        }
        match choice.finish_reason.as_deref() {
            Some("stop") => stopped = true,
            Some(_) => return Err(ThinkError::Incomplete),
            None => {}
        }
    }
    if !done || !stopped || !rest.iter().all(u8::is_ascii_whitespace) {
        return Err(ThinkError::Incomplete);
    }
    Ok(text)
}

pub(crate) fn step_request(
    model: &str,
    input: &ThinkRequest,
    history: &[crate::ToolTurn],
    mode: crate::ToolMode,
    context: &crate::ModelContext,
) -> Result<Json, ThinkError> {
    let mut body = request(model, input)?;
    body["stream"] = json!(false);
    let allow = mode == crate::ToolMode::Allow;
    body["tools"] = json!(crate::tools::definitions(
        context.mail && allow,
        context.history,
        context.edit && allow
    ));
    let instructions = crate::tools::instructions(context.edit);
    body["tool_choice"] = json!(match mode {
        crate::ToolMode::Allow => "auto",
        crate::ToolMode::FinalOnly => "none",
    });
    let messages = body["messages"].as_array_mut().expect("static request");
    if let Some(identity) = messages[0]["content"]
        .as_str()
        .filter(|_| input.assistant_name.is_some())
    {
        messages[0]["content"] = json!(format!("{instructions}\n{identity}"));
    } else {
        messages.insert(0, json!({"role": "system", "content": instructions}));
    }
    for turn in history {
        let calls: Vec<_> = turn.iter().map(|result| {
            let call = &result.call;
            let arguments = json!(call.tool)["arguments"].to_string();
            json!({"id": call.id, "type": "function", "function": {"name": call.tool.name(), "arguments": arguments}})
        }).collect();
        messages.push(json!({"role": "assistant", "tool_calls": calls}));
        messages.extend(turn.iter().map(|result| {
            json!({"role": "tool", "tool_call_id": result.call.id, "content": result.output.to_string()})
        }));
    }
    Ok(body)
}

pub(crate) fn step_reply(
    ty: &cynosure_contract::types::Type,
    body: &[u8],
    context: &mut crate::ModelContext,
) -> Result<crate::Step, ThinkError> {
    use crate::{Step, ToolCall};

    #[derive(Deserialize)]
    struct Call {
        id: String,
        #[serde(rename = "type")]
        kind: String,
        function: Function,
    }
    #[derive(Deserialize)]
    struct Function {
        name: String,
        arguments: String,
    }

    let reply: Reply = serde_json::from_slice(body).map_err(|_| ThinkError::InvalidResponse)?;
    if context.observe {
        context.usage = chat_usage(&reply.usage);
    }
    let choice = only_choice(&mut reply.into_choices()?)?;
    if choice.delta.is_some() {
        return Err(ThinkError::InvalidResponse);
    }
    let mut message = choice.message.ok_or(ThinkError::InvalidResponse)?;
    if choice.finish_reason.as_deref() != Some("tool_calls") {
        let text = message.text()?;
        if choice.finish_reason.as_deref() != Some("stop") {
            return Err(ThinkError::Incomplete);
        }
        let text = text.ok_or(ThinkError::InvalidResponse)?;
        return Ok(Step::Final(schema::decode(ty, &text)?));
    }
    let calls = message
        .tool_calls
        .take()
        .ok_or(ThinkError::InvalidToolCall)?;
    if message.text()?.is_some_and(|text| !text.trim().is_empty()) {
        return Err(ThinkError::InvalidResponse);
    }
    if calls.len() > crate::model::MAX_CALLS {
        return Err(ThinkError::InvalidToolCall);
    }
    let calls = calls
        .into_iter()
        .map(|raw| {
            let Call {
                id,
                kind,
                function: Function { name, arguments },
            } = serde_json::from_value(raw).map_err(|_| ThinkError::InvalidToolCall)?;
            if kind != "function" {
                return Err(ThinkError::InvalidToolCall);
            }
            Ok(ToolCall {
                id,
                tool: crate::tools::decode(&name, &arguments)?,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    crate::model::validate_calls(&calls)?;
    Ok(Step::Calls(calls))
}

fn chat_usage(usage: &Json) -> Option<ThinkUsage> {
    Some(ThinkUsage {
        input_tokens: usage["prompt_tokens"].as_u64()?,
        output_tokens: usage["completion_tokens"].as_u64()?,
        reasoning_tokens: usage["completion_tokens_details"]["reasoning_tokens"].as_u64(),
    })
}
