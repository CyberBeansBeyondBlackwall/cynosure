# Cynosure LLM client

`OpenAiThink` implements `cynosure_contract::think::Think` on a Tokio runtime.
Create one instance in trusted host code with `OpenAiThink::from_env()` (or
`OpenAiThink::new(base_url, model, api_key)`) and pass it to the executor as a
`Think` implementation. A call sends the task and resolved inputs, not the
executor's run and invocation IDs. The returned value is model data, not an
approval or permission to perform an action.

The adapter sends a strict `json_schema` response format to Chat Completions
and checks the model's JSON locally even if the server ignores the schema.
The root object wraps the requested value under `result` so scalar answers
work with providers that require an object schema. Supported response types
are `Text`, `Number`, `Bool`, and records, lists, and optionals built from
those. Optional fields are required keys whose values may be `null`;
adjacent `Optional` layers are not supported. `Time`, `Duration`, `EntityRef`,
`Tuple`, `Sum`, and overly deep response types fail before a request is sent.

The provider must support `response_format: json_schema` with streaming
Chat Completions. The client accepts SSE with `finish_reason: stop` and
`[DONE]`, or a complete JSON reply with `finish_reason: stop` if the server
returns JSON instead. It does not expose partial results, retry, follow
redirects, use environment proxies, or fall back to an unstructured request.
The call times out after 90 seconds and accepts at most 2 MiB of response body.
Errors omit credentials, URLs, prompts, and provider response text.

## Verification

`cargo test -p cynosure-llm-client --locked` uses synthetic replies served on
loopback. It never reads provider environment variables and does not contact
an external model.

To make an **opt-in real request** from the workspace root, choose an endpoint
and a model that supports structured outputs, and configure the host process:

```sh
export CYNOSURE_LLM_BASE_URL='https://api.openai.com/v1'
export CYNOSURE_LLM_MODEL='gpt-4o-mini'
# Inject CYNOSURE_LLM_API_KEY through your secret manager or host environment.
# Leave it unset for a local endpoint that requires no auth.
cargo run -p cynosure-llm-client --locked --example think_smoke -- --live
```

Use the API base path, not the full `/chat/completions` endpoint. Treat the
endpoint, model and credentials as host configuration; never accept them from
flows or model text. Use HTTPS for remote hosts and do not put credentials in
the URL or the repository. The example sends only a synthetic note and expects
`Structured Think returned true for the synthetic note.`

## Provenance

Selected code was adapted from nefor revision
`392808432d56dc663ec9722e336e32c67f8dbdf5`. The upstream copyright and MIT
permission notice are preserved verbatim in [LICENSE-nefor-MIT](LICENSE-nefor-MIT).

- `crates/nefor-provider-http/src/lib.rs`: additive native trust roots.
- `crates/nefor-sse/src/lib.rs`: frame boundaries and joined data fields.
- `plugins/openai-provider/src/openai.rs` and `stream.rs`: Chat Completions
  request and chunk handling, including content, refusals, finish markers,
  and standard Bearer authorization. The upstream `wire.rs` is for tracing raw
  messages; it was not copied.

There are no nefor crate dependencies.
