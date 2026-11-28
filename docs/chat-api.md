# Chat backend

The chat API uses the same local selected user and SQLite database as Inbox
and Memory. It does not introduce a new authentication mechanism. Shared
Rust types are in `cynosure_contract::chat`; the browser imports the generated
`web/generated/api.ts`. Render text parts and entity labels as literal text.
For an inline `TextPart` of shape `{ kind: "entity", id, label }`, use `label`
for display and fetch `GET /api/entity-profile?id=` plus `encodeURIComponent(id)`.
The producer supplies the opaque, user-local Memory entity UUID in `id`, not a
URL, name, source ID, or chat message ID. The read-only lookup returns a separate
`EntityProfile` with its canonical `id`, or `404` if no displayable person profile
exists for that ID. Do not fall back to raw Memory or match by label.

## Browser API

| Request | Contract |
| --- | --- |
| `GET /api/chat?before=&limit=` | `ChatHistory`. Omit `before` on the first request; pass `next_before` for older pages. Messages within a page are oldest first. |
| `GET /api/chat/events?after=` | SSE `chat` events containing `ChatChange`. Start at the history `cursor`; on reconnect `Last-Event-ID` takes precedence over `after`. |
| `GET /api/chat/messages/{message}?page=` | Fetch a message by UUID, optionally verifying that a page belongs to it. |
| `POST /api/chat` | `ChatSend` with literal text and optional message/page reply. Returns `201` and the stored message. |
| `POST /api/chat/messages/{message}/read` | Mark one assistant/service message read. Returns its current `ChatMessage`. |
| `POST /api/chat/decisions` | `ChatDecision` with message/page UUIDs, displayed page revision, and `yes` or `no`. |
| `POST /api/chat/decisions/undo` | `ChatPageRevision`. A stale or non-reversible decision returns `409`. |

Apply each SSE event as an upsert by message UUID; never reposition a message
on update. A reconnect can replay changes, so retain the highest applied
sequence. `position` and `sequence` are decimal strings, not JS numbers.
The history cursor and pending count describe the same committed journal
snapshot. SSE carries the pending count after each change. The state of a card
is the outcome of its **decision**, not a receipt for a downstream effect.

## Offline writes

After a first online chat load, the browser can queue messages (including
card replies) and yes/no decisions. The per-account journal in browser
storage holds up to 64 entries, including failed entries until dismissed.
After a reload without connectivity, the service worker restores only the
public app shell; chat history, new profiles and assistant responses require
network access. This needs a secure context (HTTPS or loopback) and access
to the public build assets without credentials.

Chat history returns `X-Cynosure-Outbox-Scope`. Replay starts only after the
current account has been verified; each replayed request asserts that scope.
The server rejects a mismatch with `412` before applying a write. The scope
is not authentication and cannot select a user. Message retries reuse their
`X-Cynosure-Send-Id` UUID; SQLite records that key alongside the committed
message and any linked service reply. A decision is never retried against a
new revision. A `409` is displayed as unconfirmed and the browser fetches
the current card. Queued writes are not delivery or execution receipts.

## Producers and readers

`web.show` accepts data edges from any node, with `text` (list of text/entity
parts), `service` (bool) and `notification` (optional plain text). In Rust,
`cynosure_app::chat::show_registration` and `show_inputs` describe the ports
and encode those values. Existing `web.notify` remains an explicit notification
request. Web command replay deduplicates publication by committed stream
sequence, even if the process stops before acknowledging the command. An
upgrade does not copy old, already acknowledged `web.notify` or digest
commands into chat. Pending decisions are discovered from their current owners.

The opt-in scheduled morning digest produces a single `Morning` message with a
typed calendar; free slots are gaps between known meetings, not assumed work
hours. Unpublished pending pages can be attached to it. Pages already shown
elsewhere are not copied or moved: the original message/page link remains their
only location. The `done` rows report only completed automatic effects
recorded by their owners; the digest does not infer or execute those effects.
See the [morning digest notes](../backend/crates/app/src/morning_digest/README.md)
for the reporting window and receipt requirements.

The server processes user messages only with `just serve --chat-replies`
and an explicitly configured `CYNOSURE_LLM_PROVIDER`. The same user's Memory tools and up to 12 compact preceding messages inform
the reply. An explicit reply target is resolved from the chat journal even
outside that window. The chat store commits the read receipt, optional
reaction or reply, and durable consumption position together. Standalone
acknowledgments add a reaction to the user message instead of a new message.
Contact replies use `kind: "contact"` with `name` and nullable `telegram`,
`phone`, and `email`; the agent selects a Memory entity, but only the local
projection populates fields. Missing or conflicting values remain absent.

The chat reply model can submit a factual correction through `edit_memory`.
The host checks the subject against current entity names and asks for
clarification when it cannot identify a single target. It commits the edit
transactionally as ordinary memory events with source `chat:<message UUID>`,
which resolves to the original message text. The reply links the entity and
lists changed values from those events. New tags enter the existing curation
queue as phantom tags.

Telegram can use `changes(after, limit)` and store its own delivery
cursor; only `notification` on creation is a request to notify. The relative
link format is `/?chat=<message>&page=<page>` (page optional), produced by
`ChatLink::href`. The web chat resolves this link to the original message and page. Delivery
and retry policy belong to the standalone Telegram worker.

## Decisions, draft replacement, and undo

Chat and legacy Inbox submit to the same owners. Draft-review buttons resolve
the exact `web.ask` result once. A comment is not an approval: existing review
loops produce a new, immutable ask invocation in the same run; chat rebinds
the existing page to that invocation and retains the old draft. The chat agent submits only comments, using the original user's text and
only if the linked pending draft is still at the revision recorded when the
server accepted the reply. The link itself does not carry a revision from
the browser. A stale comment is consumed without editing the newer page.
The workflow, not the chat agent, decides whether a comment results in a
new draft. Free-text messages, including “yes,” never submit approval or
rejection. A required exact-action
approval is always a separate card and invokes trusted approval ingress with
the same frozen request as Inbox. Curation uses the displayed choice keys and
the memory curator's revision checks. A successful response on one UI makes
that decision stale on the other.

The reference prototype's decision undo only sets status back to pending;
its “done without you” calendar undo is explicitly simulated. Neither defines
compensation for a committed effect. Here the only wired reversal is a still
active synonym merge made through the existing curation route; chat calls
`undo_tag_merge` on the exact recorded merge, and curation supplies fresh
choices if the proposal is reopened. The protocol does not reopen consumed
flow results, restore old approval invocations, or claim to undo a calendar
move, an entity-match decision, or any external effect. The product fork is
whether to defer commits briefly to allow cancellation or to define
compensation per capability. This backend does neither implicitly.

## Local reminder automation

The only supported case is the assignment flow's **local reminder recording
when a linked source flags a deadline discrepancy**. Its dedicated ask
supplies a stable case and the applicable decision answer. Generic draft
reviews and exact approvals never enroll a rule. No preference can send mail,
approve an external effect, edit a deadline, or close an assignment.

- `POST /api/chat/automation/offer` takes a `ChatLink`. It returns a case or
  `null` after resolving the exact message/page and its recorded answer.
- `GET /api/chat/automation` returns the saved rule (or `null`). To enroll,
  `POST` an `AutomationUpdate` with the eligible page as `target`; to edit,
  pass the case and current rule revision. First enrollment wins, stale writes
  return `409`, and dismissing the initial sheet explicitly saves `ask`.
- `GET /api/chat/automation/links/{message}` returns the zero-based completed
  rows with an editable rule, or `[-1]` for a rule-change service message.
  The rule update and service row commit together. These links are not inferred
  from display text. Cards' decision results are unchanged; changing a rule
  does not undo an earlier effect.

The assignment flow reads the saved preference for each new qualifying case.
It stages the rule revision with the invocation and reports a receipt only
when the corresponding Memory slot event exists. The digest shows the receipt
in its normal reporting window. In-flight assignment runs keep the flow graph
with which they were started; new scheduler occurrences use the new graph.

### Scenario views

The web timeline and assistant profile share the actor-scoped activation projection
at `GET /api/workflows/changes`. Its opaque `revision` identifies an applied change,
not a proposal. The position also serves as the read-receipt key (`POST
/api/workflows/changes/{revision}`). Only the latest revision of each scenario can
be opened (`GET /api/workflows/changes/{revision}`); the response contains current
and immediately preceding state and a checked structural graph, not workflow JSON.
If a registration is unavailable, the graph is unavailable rather than inferred.

`POST /api/workflows/rules` accepts `action: "revert"`, `name`, and the exact shown
`revision`. The app selects the predecessor under the same transition lock as
approval and restore, rechecks the exact snapshot, and records a new activation.
Reverting first enable disables the scenario. No run pin or approval gate is changed.

`/решения` and `/сценарии` create linked service replies rendered in chat as live
views. `/задачи`, `/списки` and `/день` come from `todo::command`; the «День» reply
is drawn from `GET /api/chat/day`, see `entity-sheets.md`.
