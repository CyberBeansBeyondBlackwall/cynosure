# Assignment follow-up

Trusted composition calls `assignment_followup::open` to bind the existing
scheduler event. This installs no schedule. Provision a five-field cron in an
explicit time zone using `create_schedule` or the scheduler's existing nodes.
Each occurrence is independent; there is no implicit snooze, escalation, or
resend policy. The ordinary server and received-mail evaluator are unchanged.

The scan checks named `task` and `assignment` slots as of `scheduled_at`
(using their memory history), with a strict `due < scheduled_at` comparison.
The imported status is shown as text, not used as the overdue calculation.
A closed assignment is excluded. The task inventory and owner names come
from current memory; this is not an arbitrary historical reconstruction of
removed entities or owners. An optional trusted `Scope` JSON maps task source
IDs to related imported inbox source IDs via `evidence`. With no configured
link, no mail is sent to the model. Linked mail must have been received by
the scheduled time. The judgment is advisory and must quote its source to
flag an unresolved condition or discrepancy. It cannot set a new deadline.

In `web.ask`, approve records the reviewed reminder locally; reject records
no assignment effect. No mail transport is installed. A comment of exactly
`due <RFC3339 timestamp with offset>` or `close` opens a second, explicit
confirmation card. No write occurs on comment alone. Each accepted write
uses the existing invocation-scoped slot writer; the history entry's source
links to the inputs and its run links to the browser decisions in the journal.
Other comments revise the reminder text with the configured Think adapter. The
recipient and task stay fixed. Chat keeps the same message and page, shows the
old draft, and waits for a decision on a fresh `web.ask`. Approving that ask
records only the revised reminder; a date mentioned in its text does not
change the task deadline. Invalid revisions fail without a write or a new ask.
If the assignment changed since it was reviewed, the old decision has no
effect under the single-host demo setup.

Run the local example from the repository root with a **disposable** preseeded
or imported DB (the example creates a schedule each time and writes history).
Use `{}` in the scope file for overdue-only offline review. Pick initial and
moved timestamps on opposite sides of your selected cron occurrence.

```sh
just build-web
cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app \
  --example assignment_followup -- --offline tmp/demo.sqlite tmp/scope.json \
  Europe/Moscow 0 '0 10 * * *' 2031-06-03T09:59:00+03:00 2031-06-03T10:01:00+03:00
```

For an authorized private live run, use `--live-chatgpt` with existing
ChatGPT login, `CYNOSURE_LLM_MODEL=gpt-6.2-sol` and
`CYNOSURE_LLM_REASONING_EFFORT=medium`. There is no fallback; the executable
enables chat replies in live mode and logs only provider timings and success/error. Store
the scope, database, and browser evidence under ignored private `tmp/`.

### Local automation demo

For a source-quoted deadline discrepancy, approving the reminder in chat can
prompt once for permission to record future matching reminders without asking.
No email is sent. Closing the sheet keeps manual review. The assistant profile,
rule-change service row, and completed digest row all open the same rule editor.
A later edit affects future cases, not receipts already committed.

Add a final quoted `DIGEST_CRON` argument to the local example to bind and
schedule the morning digest as well. This also accepts later RFC3339 timestamps
on stdin to advance the local demo clock; there is no network clock endpoint.
Let the first digest establish its baseline, approve a discrepancy, enable the
rule, advance past the next assignment occurrence, then past a digest whose
window includes the automatic write. Wait for each step before moving the clock.
