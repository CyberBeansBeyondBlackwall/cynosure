# Cynosure

Cynosure is a manager's assistant designed to run explicit workflows with typed
plugin inputs and outputs. The local web app exposes Inbox decisions and a
searchable, source-backed Memory view.

The Rust workspace lives in `backend/` and the Bun frontend lives in `web/`.
Run the `just` recipes from the repository root; relative paths for local
databases, archives and assets are resolved there.

Install a Rust toolchain with rustfmt and Clippy, and install `just`. Run `just`
to build, test, and lint the workspace. Run
`cargo doc --manifest-path backend/Cargo.toml --workspace --no-deps` to
browse the contract documentation.

| Crate | Responsibility |
| --- | --- |
| `cynosure-contract` | Shared types, provisional flows, approval protocol, journal and Think interfaces |
| `cynosure-base-types` | Base-type semantics and compatibility validation |
| `cynosure-plugin-channels` | Durable plugin journal, channels, and registration |
| `cynosure-flow-executor` | Execution, approval enforcement, and recovery |
| `cynosure-llm-client` | OpenAI-compatible Think adapter |
| [`cynosure-memory-store`](backend/crates/memory-store/README.md) | User-scoped memory journal, projection, and read APIs |

See `backend/crates/contract/tests/fixtures` for synthetic JSON examples.
Do not commit private notes, real datasets, provider responses containing user
data, or secrets.

Install Bun and run `just build-web` to build the browser assets into `web/dist`.
Then run `just serve` and open the URL it prints.
See the [app README](backend/crates/app/README.md)
for launch options, browser API and importer integration.

## Import the demo archive

With the app and any other readers or writers stopped, run from the repository root:

```sh
umask 077
mkdir -p tmp
just import-demo /path/to/tz_dataset.zip tmp/demo.sqlite
```

This only imports into the given local database via app `UserStorage`. It does
not serve HTTP, start a flow, or contact a model. Keep the archive, database,
SQLite sidecars and backups private and out of Git. Use a fresh database for
this demo, or back up an existing database before importing. Databases created
with an older frozen component catalog require a new path; the importer does
not migrate them.

- Organization rows produce `Person` (`name`, `position`, `role_for_leader`,
  `reports_to`, all text). The roster has no email column. The existing
  `Contact(email: Text)` component is added only for an exact attendee-name
  match with one distinct calendar email, citing that event as evidence.
- Task rows produce `Task(title: Text, status: Text)` and the existing
  `Assignment(owner: EntityRef, due: Time)`. Owners resolve by exact roster
  name; date-only deadlines use midnight at fixed UTC+03:00.
- Calendar events produce `Meeting(summary: Text, start: Time, end: Time)`.
  Floating iCalendar times use fixed Moscow time (UTC+03:00, no DST), as do
  the archive's zone-less mail timestamps. Explicit UTC calendar times stay UTC.
- Stable entity IDs use `demo:person:`, `demo:task:`, or `demo:meeting:` plus
  the input ID/UID. Evidence IDs use `demo:<filename>:<id-or-uid>`. Original
  organization/task CSV records and VEVENT blocks are retained; the entire
  leader profile is stored at `demo:leader_profile.md`.
- Mail enters the durable `mail` inbound stream as ordinary `received`
  events with `run: None`. The `Value::Record` fields are `id`, `from_name`,
  `from_email`, `sender_role`, `to`, `subject`, `body`, and `source` (all
  `Text`), plus `received` (`Time`, RFC 3339). `source` points to JSON rebuilt
  from the eight allowed CSV columns. `expected_action`, `reason`, `category`
  and any other unknown inbox columns are discarded, not copied as provenance.
  Rust consumers use `cynosure_app::mail::{registration, received_schema,
  register, reader}` with `UserStorage::open_channels()`. The importer does not
  advance a reader cursor or parse mail content for triage.

Rerunning with the same imported content is a no-op; changing only excluded
inbox columns does not change the import. A completed import refuses different
content at the same DB path. If interrupted after writes begin, retry refuses
rather than append duplicate history or mail. Use a fresh DB path, or stop all
processes using the DB and restore the **pre-import** backup as a unit (do not
reuse stale WAL/SHM files or remove the import markers). Leave the adjacent
`.import-lock` file in place; it coordinates concurrent import invocations.

To inspect the same DB locally without a provider, run:

```sh
unset CYNOSURE_LLM_PROVIDER
just serve --db tmp/demo.sqlite
```

At the printed loopback URL, use `/api/memory/entities` to browse, then
`/api/memory/entity?id=…` for components and history. Fetch cited sources at
`/api/memory/source?id=…`; the profile is available with ID
`demo:leader_profile.md`. Use the Memory screen if frontend assets are built.
Raw inbound mail is not the web approval inbox and has no browser endpoint.

## Synthetic browser walkthrough

Run `just serve-web-synthetic` and open its printed loopback URL. This fixture
uses the real router, executor and memory store with a fresh synthetic SQLite
database; it needs no login, model provider or imported archive.

1. In **Входящие**, use **Утвердить тег** and **Одобрить**. The latter resumes
   the synthetic contact-update workflow.
2. In **Память**, search for `передачи смены`, select **Ночная смена**, and
   click **Найти**. Open `demo/aster-observatory`.
3. Check the current address `night-shift@example.invalid` and the history
   entry from `synthetic-contact-review`. Open its source `demo/handoff#2`
   to verify the original synthetic shift handoff text.

For automated Chromium acceptance, run `just setup-web-browser` once and
then `just test-web-browser URL` against a fresh synthetic server. Restart the
fixture if you already made decisions from the walkthrough.

## Opt-in scenario demos

Use disposable local databases under ignored `tmp/`. These examples are
separate entry points; the normal server does not enable the scenarios or
create schedules, and the offline examples do not send mail.

- **Calendar reschedule:** the [offline example](backend/crates/app/examples/calendar_reschedule.rs)
  previews a proposed move and applies it locally only after the matching
  browser decision. The imported calendar file is not changed.
- **Assignment follow-up:** the [offline example](backend/crates/app/src/assignment_followup/README.md)
  explicitly schedules an overdue review. A comment proposing a deadline
  change or closure requires a second confirmation before writing history.
- **Morning digest:** run `just serve-morning-digest --offline DB ZONE CRON CONFIGURE_AT REPLAY_AT 0`
  with an explicit cadence and replay times. See the [digest notes](backend/crates/app/src/morning_digest/README.md).

When calendar reschedule and the digest are enabled in the same host, the
Inbox shows the digest alongside pending requests. A digest notification
completes automatically; a calendar request still waits for a browser decision.
