# Private chat reference preview

From the repository root, keep the approved archive outside the checkout. Create
`tmp/chat-reference.local.json` with private file permissions (`umask 077`):

```json
{
  "time_zone": "Europe/Moscow",
  "morning": "2026-12-10T09:00:00",
  "reviews": [
    { "mail_source": "demo:inbox.csv:<first inbox row id>", "reply_text": "<your first draft>" },
    { "mail_source": "demo:inbox.csv:<second inbox row id>", "reply_text": "<your second draft>" }
  ]
}
```

Choose two distinct rows in the original archive's `inbox.csv` received before
the demo morning and author the two reply drafts. Sender and subject come from
the imported records; the drafts and choice of rows are operator inputs, not
results of email triage. This does not infer links to people in the org chart.
The two ordinary `web.ask` runs are already pending when the schedule publishes
one unread morning message. Yes and No commit the draft review decision locally;
nothing is sent. This example does not run a model or respond to discussion.
The meeting list is imported independently and the timeline computes the gap
from meeting boundaries. For the reference archive the clock above gives five
meetings and the 13:00–15:00 gap.

```sh
just check-chat-reference "$ARCHIVE" tmp/chat-reference.local.json
just serve-chat-reference "$ARCHIVE" tmp/chat-reference.local.json
```

Set `ARCHIVE` to the absolute path of the private ZIP. The first command asserts
the reference counts and both decision outcomes on its own DB, without a listener
or private output. The second builds the UI and prints its actual loopback URL
after publication. Omit the optional final port to let the OS choose one. Each
command uses a fresh private directory under ignored `tmp/`; remove any leftover
`tmp/chat-reference-*` directories after stopping the preview. Do not share the
URL, archive, scenarios, database, or browser evidence outside approved use.

## Optional: one completed local reminder

Add this top-level field only if you explicitly authorize the existing rule to
record a reminder **in the local DB** and can personally verify the discrepancy:

```json
"opt_in_local_reminder": {
  "at": "2026-12-09T17:00:00",
  "task_source": "demo:tasks.csv:<task row id>",
  "mail_source": "demo:inbox.csv:<related inbox row id>",
  "discrepancy_quote": "<exact excerpt from the imported mail body>"
}
```

Pick an imported assignment, an explicitly related email that predates `at`,
and the excerpt showing the deadline discrepancy. Set `at` between the previous
and target mornings, in the same time zone. The scenario supplies the link, the
judgment, and consent; the import supplies the assignment, deadline, and mail.
The first scheduled digest establishes the normal receipt window. Then the
existing scheduled assignment flow verifies the quote, writes a reminder through
its usual rule, and publishes a receipt. The target morning must contain that
receipt or startup fails. The earlier digest and rule change are marked read in
the preview history so the target morning is the entry point. There is no
calendar move, deadline change, or external delivery. Without the opt-in field
there is no completed effect; no placeholder is inserted.

## Optional: task and list views

`todos` is an optional array of explicit local scenario selections. Each entry
has a `source` already imported in memory, local `date` (`YYYY-MM-DD`), and a
one-line `why`. Use `kind: "reply"` only for inbox rows requiring a personal
reply; sender, subject and letter are read from the import. The archive has no
provider reply URLs, so the letter sheet omits the external action. Use
`kind: "hands_only"` with `title` for manager-only work; a linked memory entity
can be given as `entity` (or `person` for a mail sender). Imported assignments
are not automatically personal work.

Set `monday: true` on hands-only selections intended for the Monday list, and
`todo_monday: true` at scenario level to replay the weekly schedule. Without a
schedule occurrence these stay in the list. `todo_cap` overrides the default
five new/open non-mail places; skipped candidates are counted in the report.
The existing scoped reminder scenario supplies «Жду от других» when opted in.
Opening a view or changing a task's state has no external effect.
