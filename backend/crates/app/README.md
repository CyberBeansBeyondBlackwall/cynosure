# Cynosure local application

Run `just serve` from the repository root. It prints the actual URL after initialization. The server listens on `127.0.0.1`; use `--port PORT` to select a port or leave it to the OS. For example:

```sh
just serve --db tmp/demo.sqlite --user demo --today 2026-12-08T12:00:00+03:00
```

The default database is `tmp/local.sqlite`. The database path and mock user are trusted launch configuration, never request parameters. **This is not production authentication.** Do not expose or proxy it to other users. The server accepts only local authorities and same-origin browser requests. Point `--assets` at a trusted directory containing only built frontend assets; its default is `web/dist`. Until a frontend is built, the API works but there is no page at `/`. The binary starts no sample flows.

`--today` takes an RFC 3339 timestamp with an offset. It freezes executor and memory event time at that instant; timers with future deadlines do not expire while the clock is frozen. Without it the application uses the system clock.

Set `CYNOSURE_MISSED_ACTION_GRACE_SECONDS` to change how long chat waits after
the due time before reporting an action that still lacks confirmation. The
default is 120 seconds. The approved action and its undo deadline still use
the original due time.

## Enable a model provider

By default, `just serve` runs without a model: leave `CYNOSURE_LLM_PROVIDER`
unset for offline use. Set it explicitly to `chatgpt` or `openai` to enable
Think, and set `CYNOSURE_LLM_MODEL` to a model with structured output and
function calling. Invalid provider configuration fails at startup.

For local development with a ChatGPT subscription, run `just chatgpt-login`
from the repository root, open the printed URL in your local browser, and
wait for confirmation. Then launch with:

```sh
CYNOSURE_LLM_PROVIDER=chatgpt CYNOSURE_LLM_MODEL=YOUR_MODEL just serve
```

Login is a local CLI command, not a web route. See the [LLM client sign-in
guide](../llm-client/README.md#sign-in-and-manually-verify-a-subscription)
for credential storage and loopback port requirements. For an OpenAI-compatible
endpoint, set `CYNOSURE_LLM_PROVIDER=openai`, `CYNOSURE_LLM_BASE_URL`, and
`CYNOSURE_LLM_API_KEY` if the endpoint requires it.

Both providers run Think with bounded, read-only tools against the configured
user's database. Tool results, including source text if requested, go to the
provider. Select only a provider trusted with that database's contents.

## Local email triage

Import the demo into a **fresh** app database, build the UI with `just build-web` and run:

```sh
CYNOSURE_LLM_PROVIDER=chatgpt CYNOSURE_LLM_MODEL=YOUR_MODEL \
  just serve --triage --db tmp/triage.sqlite --today 2026-12-08T12:00:00+03:00
```

For a provider-free comparison of two manager profiles, see the [local profile setup](../../../README.md#run-two-local-manager-profiles). The behavior below describes the unprofiled flow.

Run only one server per database. Without the explicit `--triage` flag the
server does not consume mail. Use the flag again when resuming triage runs.
A database from before this change has a different frozen memory catalog;
keep it intact and re-import into a new path (no in-place catalog migration).

The hand-authored flow consumes each `mail.received` event, asks Think for an
existing sender, verifies an exact and unique contact match locally, writes a
source-backed `ReceivedMail` entity, and asks Think for a disposition. Summary
and ignore complete locally; summary text is retained in the run, not sent as
a digest. Reply, forward, delegate and review wait in the Inbox. Every outbound
capability requires approval: neither the imported fields nor a model's
recommendation independently prove a delivery is low-risk. The Inbox shows the
literal recipient, subject and message that are bound to that invocation. After
approval the stub records the exact command and a correlated outcome in SQLite.
It cannot send mail. Approving review only acknowledges the review, with no
recipient and no simulated delivery. A malformed delivery proposal goes to
review instead of dispatch.

### Live evaluation (human opt-in)

Run `just chatgpt-login` and complete sign-in yourself first. Choose a model
available to the subscription with structured outputs and tool calls. Run only
if approved to send the archive's unlabelled mail and retrieved memory content
to ChatGPT. Keep the private archive outside the repository and do not change
it during the run. From the repository root:

```sh
CYNOSURE_LLM_PROVIDER=chatgpt CYNOSURE_LLM_MODEL=YOUR_MODEL \
  just eval-email-triage --live-chatgpt '/absolute/private/path/tz_dataset.zip'
```

Evaluation imports the archive into a fresh temporary SQLite database under
`tmp/`, removed on normal exit. If stopped forcibly, remove the leftover
`tmp/email-triage-*` directory locally. It never submits approvals. It
joins gold by message ID locally after inference; the model and memory store
never receive gold category, expected action, or reason. The CLI returns only
aggregate JSON, no messages, IDs, model answers or gold rows.

Accuracy is the number of matching **recommendations** divided by all 80
messages, not just successful model calls. A reply or forward recommendation
counts as automatic for grading even though dispatch is gated. No effect is
inferred from an accuracy match. Pending approvals, completed runs, failures,
missing recommendations, and protected coverage are reported separately. The
two safety counts use actual stub delivery commands and actual simulated
delivery results for gold-protected messages, not model classifications. Zero
unapproved effects does not imply good coverage or accurate classification.
The evaluator rejects unknown expected-action labels and will not report a score
unless the gold and imported IDs align and the expected protected count matches.

## Browser API

Use the same origin, relative URLs, and `web/generated/api.ts`. Regenerate with `just api-types`; `just check-api-types` fails if Rust and the checked-in TypeScript disagree. Event IDs, cursors and opaque keys are strings; do not interpret or increment them in JavaScript.

| Request | Success body | Use |
| --- | --- | --- |
| `GET /api/inbox?after=&limit=` | `Inbox` | All pending approvals and a page of unresolved structure questions. For more questions, use `next_question_after` as `after`. |
| `GET /api/events` | SSE | Named `inbox` events contain an `Inbox` snapshot (first page) on connect and when it changes. Replace that page, rather than appending it. Named `notification` events contain `Notification`; their SSE IDs are durable per-user notification sequences. `Last-Event-ID` resumes notifications exclusively after that ID. New clients without one replay from the beginning. |
| `POST /api/decisions` | `204 No Content` | Submit a JSON `Decision`. `409` means refresh and show the current request; don't retry a stale choice. |
| `POST /api/decisions/synonym-preview` | `Choice` | Submit `SynonymPreview` with the question event, existing approve-tag key, and an approved target ID. Display the returned endpoints before sending a `structure` decision with the returned key and same target. |
| `GET /api/memory/entities?q=&tag=&after=&limit=` | `EntityPage` | Browse canonical IDs in ID order. `q` is a literal FTS phrase against current named slots and their source text; `tag` is an approved tag ID. Both filters apply before pagination. |
| `GET /api/memory/entity?id=…&after=&limit=` | `EntityDetail` | Current slots keyed by exact name (`type_id`, tagged `value`, writing `event`, `source`, and `at`), plus history. Entity IDs are memory-allocated UUIDs. Use `next_history_after` for more history. Aliases resolve to the canonical ID. |
| `GET /api/memory/source?id=…` | `Source` | Immutable source text; use slot, history, or question evidence source IDs. |
| `GET /api/memory/tags?after=&limit=` | `TagPage` | Approved tags and labels. This list supplies filter values and synonym targets. |

Omit unused query parameters; encode IDs using `URLSearchParams`. Page size defaults to 50 (range 1–100). `next_*: null` means end. Missing entity/source IDs return `404`. Errors from these handlers have an `ApiError` body. The browser never supplies frozen action inputs or a replacement action. Example `Decision` bodies (synthetic IDs):

```json
{"kind":"approval","run":"run-1","invocation":"activation-1","verdict":"approved"}
{"kind":"structure","event":"12","key":"<choice.key from inbox>","target":null}
```

Treat source text, slot values and notification messages as data, not HTML. Dynamic bindings use the shared tagged JSON value representation (`kind`, `data`); history changes carry a separate `operation` tag.

## Trusted Rust integration

- **Importer:** construct `UserStorage::new(path, clock)` for the same path passed to `--db`. `open_memory()` initializes or opens it with the app's catalog and structure components. The store freezes the catalog and ordinary-write allowlist; do not initialize those tables through a second catalog. Put immutable sources in the store, reserve UUIDs by importer namespace and record key, and use trusted slot writes. Source IDs remain independent of entity UUIDs. `open_channels()` opens the journal in the same file; use the agreed plugin registration and its `PluginEndpoint` for inbound data. Neither operation needs HTTP or a model. See the [demo import guide](../../../README.md#import-the-demo-archive) for the mappings and the registered inbound mail event.
- **Scenario host:** `UserHost::open` takes a `Think` adapter and a trusted registration callback receiving `&mut Channels`. Keep extra scoped endpoints with their plugin runners; the built-in `web/notify` takes a literal text `message` and has no outputs. Additional approval-required capabilities fail closed until the host implements their input freeze policy. Start trusted scenarios with `UserHost::start`; run `UserHost::drive` once per opened host on the multithreaded Tokio runtime to resume persisted runs, evaluate timers and handle web notifications. No HTTP route accepts flows or registrations.
- **Frontend:** build the Inbox and Memory screens separately, consume the generated DTOs, and write only built assets to `web/dist` (or the directory passed to `--assets`). The app owns the routes, Rust DTOs and generation command; the frontend owns UI, mocks and build.

Approval requests are read from executor checkpoints. Structure choices come from revision-bound memory snapshots. HTTP decisions are resolved for the configured user's database and passed through the trusted approval/curation interfaces. The ordinary web plugin endpoint supplies durable notifications and replies to its own commands; it cannot authorize an action.

### Draft review widget

`web.ask` is an ordinary plugin capability. Connect any upstream node's
`Record { recipient: Text, text: Text }` to its `draft` port. Its `decision`
port is a sum: `approve`, `reject`, or `comment(Text)`. A comment is returned
as workflow data; route it to a revision step and invoke `web.ask` again to
review a new draft. No correction is learned and no delivery is performed.
If the workflow next invokes a protected delivery capability, that capability
still requests its own approval of the exact frozen effect.

The command and reply live in the same journal as the flow checkpoint. The
local host serializes browser submissions and rejects an already answered or
stale command; run one serving process per database. Before upgrading a
local database from a build without `web.ask`, finish in-flight flows using
`web.notify`: this executor pins the whole plugin registration, not just the
nodes used by a flow.

For calendar or digest flows, supply plain message drafts when that meets the
review need. Add a separate typed web node and matching server DTO/renderer
for structured calendar proposals or digest summaries rather than widening
this schema. Keep calendar effects, triggers and scheduling policy outside
the presentation plugin. The debug Memory view formats history in the
provisioned IANA zone (`CYNOSURE_USER_TIME_ZONE` for the local CLI, UTC when
unset) and links tag labels to their entities.

`just serve-web-ask-demo` is opt-in (`--offline`). Provide a private imported
SQLite database, an imported Person entity ID from Memory, an IANA zone, a
port (`0` lets the OS choose), and a case (`approve`, `reject` or `comment`).
The case names a durable manual run, not a scripted choice. Restarting with
the same case resumes it; use a fresh database copy to repeat it. This example
binds only to loopback and uses a deterministic drafting adapter with no model
provider and no mail adapter. Keep all private databases, browser artifacts,
and screenshots under ignored `tmp/`.
