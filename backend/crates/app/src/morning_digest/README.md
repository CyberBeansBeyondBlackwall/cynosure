# Morning digest

Bind `morning_digest::flow()` to `morning_digest::EVENT` in a user scheduler
configuration. Binding only installs the flow; schedules are created or edited
through the scheduler. The normal CLI does not opt in. The offline example
uses the cadence and zone passed by the operator, creates a schedule only if
none exists for this event, and never changes an existing schedule. Use a
private scratch database for replay.

The scheduled instant (not process wake-up time) chooses the local date and
ends the since-yesterday interval. Meeting rows overlap the half-open local
day. The activity counts are distinct inbound messages by receive time and
calendar meetings whose end falls in that interval; they do not imply triage
or transcription completed. The task import represents date-only deadlines;
tasks due today are not overdue. On a catch-up run, rows use current memory,
not a reconstructed historical snapshot.

The inbox displays the newest scheduled digest and uses the live inbox for
pending decisions and the first three open curation questions. It reuses the
existing decision endpoint and shows no synthetic question for an empty queue.
The optional private draft in the example exercises that same inbox without
installing a sending adapter or a model.

## Chat publication and automation receipts

Chat takes current actionable pages when the morning message is published.
This is not a historical decision snapshot on catch-up. Pages already published
keep their canonical message and page links; including them in the morning
report would require a read-only reference in the chat contract. Decisions
first seen after publication have their own messages. The calendar reports
only the gaps bounded by known meetings, not assumed office hours.

An effect owner calls `record_completed_effect(&UserHost, &CompletedEffect).await`
from trusted app code only after a durably verified automatic success under an
opt-in. Provide a stable namespaced effect ID, actual completion time in UTC
epoch milliseconds, displayable action and reason, and the exact rule ID,
revision and display label at execution time. Recover and retry with the same
receipt if interrupted; a replay is shown once. Enqueue it before publication
of its covering summary; late receipts do not rewrite old messages. A manual
approval, imported calendar row, or candidate action is not a receipt.

The report reads the immutable journal for the same schedule between the
previous scheduled occurrence (exclusive) and the current one (inclusive).
The first occurrence establishes the baseline with an empty report. The
reporting flow does not select or execute effects or change rule preferences.

## Agent step

`collect` replies with the day and the candidates (pending decisions, open
tasks for today, mail receipts, the plan, meetings) as compact JSON text. The
`compose` think node returns the typed filling: decision order, shown tasks
(at most the todo cap of action tasks; mail does not count), mail receipts as
own rows or folded into «Остальное», Day groups with legend labels, and notes.
`Compose` checks each filling and feeds diagnostics back up to three calls; a
failed attempt leaves the run at `compose` with a backoff (30 s doubling to
15 min), and the user gets one service message per morning. There is no
fallback filling; `StubModel` exists only for tests and the offline preview.
While a morning is composing, new decisions wait for its carousel instead of
getting a message of their own.

Every model call of the step is a row in `morning_usage` (input, output and
reasoning tokens when the provider reports them); the driver logs the morning
total. The reasoning effort is `compose::EFFORT`, set on the step's spec.
