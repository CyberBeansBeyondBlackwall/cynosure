//! Chat Completions request and SSE choice handling adapted from nefor's
//! OpenAI provider. See LICENSE-nefor-MIT and README.

use cynosure_contract::think::ThinkRequest;
use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::{ThinkError, schema, sse};

pub(crate) fn request(model: &str, request: &ThinkRequest) -> Result<Json, ThinkError> {
    let schema = schema::response(&request.spec.response)?;
    if !schema::bindings_match(&request.spec.inputs, &request.inputs) {
        return Err(ThinkError::InvalidInputs);
    }
    let user = json!({"task": request.spec.task, "inputs": request.inputs});
    Ok(json!({
        "model": model,
        "messages": [{"role": "user", "content": user.to_string()}],
        "stream": true,
        "n": 1,
        "response_format": {"type": "json_schema", "json_schema": {
            "name": "cynosure_think", "strict": true, "schema": schema
        }}
    }))
}

#[derive(Deserialize)]
struct Reply {
    error: Option<Json>,
    choices: Option<Vec<Choice>>,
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

fn choices(payload: &[u8]) -> Result<Vec<Choice>, ThinkError> {
    let reply: Reply = serde_json::from_slice(payload).map_err(|_| ThinkError::InvalidResponse)?;
    if reply.error.is_some() {
        return Err(ThinkError::ProviderError);
    }
    reply.choices.ok_or(ThinkError::InvalidResponse)
}

pub(crate) fn content(stream: bool, body: &[u8]) -> Result<String, ThinkError> {
    if stream {
        return stream_content(body);
    }
    let mut choices = choices(body)?;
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
        let mut choices = choices(payload.as_bytes())?;
        if choices.is_empty() {
            continue; // Usage-only chunks carry no assistant choice.
        }
        let choice = only_choice(&mut choices)?;
        if stopped
            || choice.message.is_some()
            || (choice.delta.is_none() && choice.finish_reason.is_none())
        {
            return Err(ThinkError::InvalidResponse);
        }
        if let Some(delta) = choice.delta
            && let Some(chunk) = delta.text()?
        {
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
