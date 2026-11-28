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
work with providers that require an object schema. Plain enums use string
values. Sums carrying data use objects with a `variant` and, where defined,
its `payload`. Tuples use numbered object fields. A duration has `amount` and
`unit` fields. Timestamps and entity references use strings. Optional fields
are required keys whose values may be `null`. An optional inside another
optional uses a `value` wrapper to distinguish its null from the outer null.
Schema mismatches report the affected JSON pointer when the result parses.

The provider must support `response_format: json_schema` with streaming
Chat Completions. The client accepts SSE with `finish_reason: stop` and
`[DONE]`, or a complete JSON reply with `finish_reason: stop` if the server
returns JSON instead. It does not expose partial results, retry, follow
redirects, use environment proxies, or fall back to an unstructured request.
The call times out after 90 seconds and accepts at most 2 MiB of response body.
Errors omit credentials, URLs, prompts, and provider response text.

## Select a provider

Use `ConfiguredThink::from_env()` in trusted host code. For the local application, see [Enable a model provider](../app/README.md#enable-a-model-provider). The adapter implements both
`Think` (without tools) and `ModelStep` (for `MemoryThink::open`). Set
`CYNOSURE_LLM_MODEL` and choose `CYNOSURE_LLM_PROVIDER`:

| Value | Endpoint and credentials |
| --- | --- |
| `openai` (default if unset) | `CYNOSURE_LLM_BASE_URL` and optional `CYNOSURE_LLM_API_KEY`; for OpenAI-compatible hosts such as local models or OpenRouter |
| `chatgpt` | Fixed ChatGPT subscription Responses endpoint and Cynosure's own OAuth credentials; ignores the API URL and key variables |

For ChatGPT, set `CYNOSURE_LLM_REASONING_EFFORT=medium` to explicitly request
medium reasoning effort. Unset it to omit the reasoning setting. Other values
are rejected by the ChatGPT adapter; the `openai` adapter ignores this variable.

Use `chatgpt` for local development only, not a shared deployment or cost
measurements. Nothing in a flow can select a provider, send credentials to
another endpoint, or initiate login.

### Sign in and manually verify a subscription

On macOS or Linux, run `just chatgpt-login` from the repository root.
For standalone client testing, the equivalent command is:

```sh
cargo run --manifest-path backend/Cargo.toml -p cynosure-llm-client --locked --bin cynosure-chatgpt-login
```

Open the printed authorization URL in a local browser, sign in with the
subscription, and return to the terminal. Login uses OAuth authorization
code + PKCE with a state-checked redirect. The registered redirect requires
TCP port 1455 on `127.0.0.1`; if it is busy, close the conflicting listener
before retrying. Do not share the authorization URL or redirect URL.

Use the same OS account and app data directory for sign-in and model calls.
The command prints success only after saving `chatgpt-auth.json` under
`~/Library/Application Support/cynosure/` on macOS, or
`$XDG_DATA_HOME/cynosure/` (`~/.local/share/cynosure/` by default) on Linux.
The directory and files must be private (created as `0700` and `0600`);
credentials are stored on disk, not in a keychain. Do not put the app data
directory in a Git checkout. Cynosure does not read Codex or nefor sessions.
On a model HTTP 401, it refreshes from the token endpoint, saves any rotated
credentials, and retries the original POST at most once. If the token
endpoint rejects the grant, run the login command again.

Set `CYNOSURE_LLM_MODEL` to a model available to the subscription that
supports Responses structured output (and function calling for the memory
check), then run:

```sh
export CYNOSURE_LLM_PROVIDER=chatgpt
cargo run --manifest-path backend/Cargo.toml -p cynosure-llm-client --locked --example think_smoke -- --live
cargo run --manifest-path backend/Cargo.toml -p cynosure-llm-client --locked --example memory_think_smoke -- --live
```

Both send only synthetic data. The first should report a successful
structured answer about the blue folder. The second checks that the model
used memory tools and produced the expected answer.

ChatGPT uses `text.format` for the strict answer schema and accepts output
only from completed SSE responses. It validates the event stream even when the
subscription endpoint does not label it `text/event-stream`; it does not fall
back to a JSON or unstructured response. In `MemoryThink`, Responses function
calls go through the same typed validation, budget and audit as Chat
Completions. The adapter sends `store: false` and replays the prior response
items (including opaque encrypted reasoning, if returned) and matching
`function_call_output` items in memory for that invocation only. Neither
prompts nor wire payloads are logged by the adapter.

## Verification

`cargo test --manifest-path backend/Cargo.toml -p cynosure-llm-client --locked` uses
synthetic replies served on loopback. It never reads provider environment
variables and does not contact an external model.

To make an **opt-in real request** from the repository root, choose an endpoint
and a model that supports structured outputs, and configure the host process:

```sh
export CYNOSURE_LLM_BASE_URL='https://api.openai.com/v1'
export CYNOSURE_LLM_MODEL='gpt-4o-mini'
# Inject CYNOSURE_LLM_API_KEY through your secret manager or host environment.
# Leave it unset for a local endpoint that requires no auth.
cargo run --manifest-path backend/Cargo.toml -p cynosure-llm-client --locked --example think_smoke -- --live
```

Use the API base path, not the full `/chat/completions` endpoint. Treat the
endpoint, model and credentials as host configuration; never accept them from
flows or model text. Use HTTPS for remote hosts and do not put credentials in
the URL or the repository. The example sends only a synthetic note and expects
`Structured Think returned true for the synthetic note.`

## Think with memory tools

Use `MemoryThink::open(model, store.reader(), max_steps)` as the shared
`Think` implementation when the flow needs memory. Construct it once per user
in trusted host code on a Tokio runtime, with a model such as
`Arc::new(ConfiguredThink::from_env()?)`. The reader selects the database for both
memory reads and the audit; there is no separate database or tag callback to
wire. The model receives neither the database path nor a memory writer. Tool
results, including full source text when it fits the result budget, are sent to the configured
provider; only select a provider trusted with that user's memory. Structured
answers are not permission to write.

`ModelStep::step(&ThinkRequest, &[ToolTurn], ToolMode) -> StepFuture<'_>`
returns either typed `Step::Calls(Vec<ToolCall>)` or a schema-checked
`Step::Final(Value)`. This API does not run tools; `MemoryThink` does, and
also validates the final value from injected models. For this API the OpenAI-compatible endpoint
must support **non-streaming** Chat Completions with both function tools and
`response_format: json_schema`. A `tool_calls` reply must contain calls, not
answer text; a `stop` reply must contain the final JSON. The original standalone
`OpenAiThink` implementation of `Think` still uses the no-tools streaming path.

Tool arguments are JSON objects with the listed keys (no extras):

| Tool | Arguments | Successful result |
| --- | --- | --- |
| `find_entities` | `slots`, `field_filters`, `tag_ids`, `after`, `limit` | Sorted canonical IDs satisfying **all** filters. `after` is exclusive; use `null` initially and `[]` for unused filters. |
| `read_entity` | `id` | Canonical entity with `slots` keyed by name, each with `type_id`, full typed `value`, `event`, `source`, and `at`. `null` if missing. |
| `links`, `backlinks` | `id`, `limit` | Outgoing/incoming links with `from`, `target`, slot `name`, `type_id`, and `field`. |
| `search_text` | `text`, `limit` | Literal FTS phrase matches in source and slot text. Slot hits include name, type, writing event, and source ID. The limit applies separately to each hit kind. |
| `list_slot_names` | `type_id`, `limit` | Existing names and usage counts, most used first, then name. |
| `list_tags` | `after`, `limit` | Canonical tag IDs and labels in ID order, with `status` (`approved` or `phantom`) and `approved` (boolean). Page with the last ID. |
| `read_source` | `id` | Complete stored text by source ID (not a path); `null` if missing. |
| `history` | `id`, `after`, `limit` | Change events of an entity in order: event number, time, source ID, operation, slot values before and after. Advertised only with `ObservedOptions::history`. |

A slot filter is `{ "selector": { "type_id": "Text", "name": "summary" },
"value": { "kind": "text", "data": "Example" } }`. Set `value` to `null`
for presence only, or `name` to `null` to match any name of the specified type.
A field filter has the same `selector` and a `fields` array of `{ "field",
"value" }` pairs; fields in one group must match together on one record slot.
Values use the shared tagged `Value` format and must match the declared type.
Before suggesting a new slot name or tag, consult the corresponding list and
reuse a suitable one; pending tags are visible but not actionable filters.

An invalid call batch is rejected before any reads; a read failure returns a
redacted tool error. Results use `{"ok":true,"result":…}` or
`{"ok":false,"error":…}`. Tool arguments are capped at 16 KiB and successful
result payloads at 64 KiB of JSON; oversized results fail rather than being
truncated.
The budget is 1–16 model turns, with at most 8 calls per non-final turn;
the last turn is answer-only. Each `limit` is 1–50 and each filter list
allows up to 16 entries.

Tag filters use user-approved tags from the same memory store. Supply tag
entity IDs (canonical or synonym IDs), not labels. An unknown, phantom, or
rejected tag matches nothing. In an existing store without tag schemas, tag
filters return an empty result and untagged searches work as usual. All
filters are applied before the limit. Each page read observes its own SQLite
snapshot, so concurrent curation or memory edits can change results during
or between tool calls.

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
function calling and structured output, then run from the repository root:

```sh
cargo run --manifest-path backend/Cargo.toml -p cynosure-llm-client --locked --example memory_think_smoke -- --live
```

This example only uses a fresh disposable SQLite file with a synthetic roster
and synthetic outage email. It seeds an approved Backend tag and asks the
model to use its ID in the lookup. Expect a success line: the example checks for a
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

- `plugins/chatgpt-provider/src/auth/{pkce,oauth,refresh,store}.rs`: PKCE,
  loopback callback, token grants, account routing and atomic token replacement.
- `plugins/chatgpt-provider/src/responses/{headers,request,stream}.rs`:
  Responses headers, request items, and SSE item and terminal event handling.
  The nefor dispatcher and its runtime were not copied.

There are no nefor crate dependencies.
