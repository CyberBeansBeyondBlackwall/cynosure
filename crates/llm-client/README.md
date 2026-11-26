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

## Think with memory tools

Use `MemoryThink::open(model, reader, user_db, tags, max_steps)` as the
shared `Think` implementation when the flow needs memory. Construct it once
per user in trusted host code on a Tokio runtime: pass `store.reader()`, the
**same absolute database path** used to open that store, and a model such as
`Arc::new(OpenAiThink::from_env()?)`. The client has no memory writer and the
model cannot choose a database. Tool results, including full source text when
requested, are sent to the configured provider; only select a provider trusted
with that user's memory. Structured answers are not permission to write.

`ModelStep::step(&ThinkRequest, &[ToolTurn], ToolMode) -> StepFuture<'_>`
returns either typed `Step::Calls(Vec<ToolCall>)` or a schema-checked
`Step::Final(Value)`. This API does not run tools; `MemoryThink` does, and
also validates the final value from injected models. For this API the provider
must support **non-streaming** Chat Completions with both function tools and
`response_format: json_schema`. A `tool_calls` reply must contain calls, not
answer text; a `stop` reply must contain the final JSON. The original standalone
`OpenAiThink` implementation of `Think` still uses the no-tools streaming path.

Tool arguments are JSON objects with the listed keys (no extras):

| Tool | Arguments | Successful result |
| --- | --- | --- |
| `find_entities` | `components`, `attributes`, `tag_ids`, `after`, `limit` | Sorted canonical IDs satisfying **all** filters. `after` is exclusive; use `null` initially and `[]` for unused filters. |
| `read_entity` | `id` | Canonical entity with typed component `data`, `event`, `source`, and `at`; `null` if missing. |
| `links`, `backlinks` | `id`, `limit` | Outgoing/incoming links with `from`, `target`, `component`, and `field`. |
| `search_text` | `text`, `limit` | Literal FTS phrase matches, with `kind` (`source` or `component`) and IDs/provenance. The limit applies separately to each kind. |
| `read_source` | `id` | Complete stored text by source ID (not a path); `null` if missing. |

Each attribute is `{ "component": "Contact", "field": "email", "value":
{ "kind": "text", "data": "i.ivanov@example.invalid" } }`. Values use the
shared tagged `Value` format and must match the field type. An invalid call
batch is rejected before any reads; a read failure returns a redacted tool
error. Results use `{"ok":true,"result":…}` or `{"ok":false,"error":…}`.
The budget is 1–16 model turns, with at most 8 calls per non-final turn;
the last turn is answer-only. Each `limit` is 1–50 and each filter list
allows up to 16 entries.

For tag filtering pass `Some(Arc<TagQuery>)`, with this exact callback type:

```rust
Fn(&EntityId) -> Result<BTreeSet<EntityId>, Box<dyn std::error::Error + Send + Sync>>
    + Send + Sync
```

Use a same-user, read-only query from the tag owner that returns **all**
current canonical members of the supplied tag ID (empty if absent). The client
intersects memberships and pages component/attribute matches, applying the
result limit only after intersecting. There is no duplicate tag schema; with
`None`, a nonempty tag filter returns a tool error. As with separate memory
reads, the tag lookup and memory pages do not form one shared snapshot.

The client records attempts in `llm_tool_audit` in that user's SQLite file.
Rows correlate run and invocation IDs, generated attempt ID, and one-based
step and call ordinals. A row commits as `started` before each read and is
updated to `ok` or `error` after the read. An interrupted attempt may leave a
`started` row; a retry of the invocation has its own attempt ID. Audit failure
aborts Think; the client does not persist model call IDs, parameters, result
payloads, prompts, raw source text, or credentials in the audit. Only bounds-
checked batches actually dispatched for execution can produce rows.

### Opt-in synthetic memory run

Set the same provider variables as above, choosing a model that supports both
function calling and structured output, then run from the workspace root:

```sh
cargo run -p cynosure-llm-client --locked --example memory_think_smoke -- --live
```

This example only uses a fresh disposable SQLite file with a synthetic roster
and synthetic outage email. Expect a success line: the example checks for a
match for `ivan` with reasons and verifies both lookups in the saved audit.
It does not print model output.
Ordinary tests simulate this scenario without contacting a real provider.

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
