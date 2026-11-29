# Cynosure

Cynosure is a manager's assistant designed to run explicit workflows with typed
plugin inputs and outputs. The local web app opens on a typed chat thread for messages and decisions,
with a separate searchable, source-backed Memory view.

[Технический обзор проекта](docs/overview.md)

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

For private workflow history, isolated trials, and exact-version approval, see
the [authored workflow host adapters](docs/authored-workflow-host.md).
Do not commit private notes, real datasets, provider responses containing user
data, or secrets.

Install Bun and run `just build-web` to build the browser assets into `web/dist`.
Then run `just serve` and open the URL it prints.
See the [app README](backend/crates/app/README.md)
for launch options, browser API and importer integration.

## Run two local manager profiles

Create one JSON config per manager under `tmp/`. Give each a distinct `id`, a
fresh SQLite path (relative to its config file, or absolute), and its own
`instructions` for priorities, decisions, and style. For example, save this
as `tmp/one.json`:

```json
{
  "id": "one",
  "database": "one.sqlite",
  "instructions": "Review internal facilities requests before assigning them.",
  "triage": {"mode": "review"}
}
```

A second config, `tmp/two.json`, can authorize one exact synthetic event for
simulated delegation. This example matches a mail CSV row for `check` on
`2031-01-02 11:12` (the importer adds seconds and UTC+03:00):

```json
{
  "id": "two",
  "database": "two.sqlite",
  "instructions": "Let Facilities handle the whiteboard room check.",
  "triage": {
    "mode": "delegate_exact",
    "mail": {
      "id": "check",
      "received": "2031-01-02T11:12:00+03:00",
      "from_name": "Casey",
      "from_email": "casey@office.test",
      "sender_role": "Facilities",
      "to": "manager@office.test",
      "subject": "Room check",
      "body": "Please check whether the whiteboard is in room B."
    },
    "recipient": "facilities@office.test",
    "message": "Check the whiteboard in room B."
  }
}
```

Prepare separate synthetic archives following the format below. Each
`leader_profile.md` must match that manager's `instructions` exactly, including
newlines. To compare decisions, include the same mail row in both archives.
Import each archive before starting its server:

```sh
umask 077
cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app -- import-demo tmp/one.zip --profile tmp/one.json
cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app -- import-demo tmp/two.zip --profile tmp/two.json
just build-web
# Run in separate terminals and open the respective printed loopback URLs.
just serve --profile tmp/one.json --offline-triage
just serve --profile tmp/two.json --offline-triage
```

The first Inbox asks for review. The second shows a simulated delegation
notification; no mail is sent. `--offline-triage` never initializes a provider.
`--profile` replaces `--db` and `--user`. The app locks the database to its
manager ID, instructions and triage configuration on first use. A different
configuration (including a changed policy), a missing profile, or a previously
initialized unbound database is rejected; use a new DB if changing the config.
Keep the configs, archives, databases and sidecars private. Run one server per
DB and stop it before importing. Without `--profile`, existing commands and
triage behavior are unchanged for unbound databases.

The operator must review the entire synthetic event and literal delegation
before configuring `delegate_exact`; this is not automatic risk classification.
All addresses in the grant must end in `.test`. The dispatcher checks the actual
inbound journal event and exact effect, not profile prose, model output, or CSV
classification labels. Any change to the event requires review. Ordinary
capability approval gates remain intact for financial, HR, client commitment,
leadership and uncertain mail. This is loopback-only demo provisioning, not
production authentication, OS-user isolation, or a way to transfer data between
managers.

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

For an archive-backed composite morning, see [Private chat reference preview](docs/chat-reference-preview.md).

Install Bun (and make sure Git is on `PATH` on Unix). From the repository
root, run `just serve-web-synthetic` and open its printed loopback URL.
The recipe builds the browser assets before starting the server. This fixture
uses the real router, executor and memory store with a fresh synthetic SQLite
database; it needs no login, model provider or imported archive.

1. In **Чат**, use **Да** on the tag proposal and the contact-update
   approval. The latter resumes the synthetic contact-update workflow.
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
chat shows the digest and actionable decision cards. Publishing a digest
does not require approval; a calendar request still waits for a browser decision.

## Chat API

The browser uses the durable typed chat API. The legacy Inbox API remains
available and submits decisions to the same owners. See
[the chat API contract](docs/chat-api.md) for pagination, streaming, decisions,
producer inputs, and opt-in assistant replies.

## Telegram notifications (opt-in)

The web server never starts the Telegram worker. `just run-telegram` starts a
separate worker for one already initialized user database. It sends only the
short text a flow explicitly marks as a notification on a new chat message,
plus a link to that message (and its page, if present). Replies, reads, edits,
and decisions do not send anything by themselves. Keep notification text safe
to display in Telegram; chat contents and drafts are not included automatically.

For local verification, run `just test`. The Telegram tests use disposable
synthetic databases and a loopback HTTP mock; they need no bot or network
access outside the machine. To run the real worker, set these environment
variables in its process (not in command-line arguments or a committed file):

| Variable | Value |
| --- | --- |
| `CYNOSURE_TELEGRAM_ENABLED` | `1` to enable sending explicitly |
| `CYNOSURE_TELEGRAM_DB` | Absolute path to the same initialized SQLite database the web host serves for this user |
| `CYNOSURE_TELEGRAM_WEB_ORIGIN` | Bare HTTPS origin reachable by the recipient, with no path, query, fragment, or credentials |
| `CYNOSURE_TELEGRAM_CHAT_ID` | Operator-approved numeric Telegram chat destination |
| `CYNOSURE_TELEGRAM_BOT_TOKEN` or `CYNOSURE_TELEGRAM_TOKEN_FILE` | Bot token, injected privately via the environment or an explicit absolute file path |

For the Mini App session endpoint, private proxy configuration and opt-in
notification deep links, see [Telegram Mini App server](docs/telegram-mini-app.md).

Run one worker per user database. Keep its configured origin and recipient
paired with that database across restarts; outstanding notifications use the
current configuration. First startup skips existing history. Later startups
resume the independent Telegram cursor, including creations while the worker
was stopped. To stop sending, stop the worker and remove its enable flag.

**Delivery limits.** Telegram `sendMessage` has no idempotency key. The worker
commits its position before attempting a send so a restart cannot retry an
ambiguous request. A crash, timeout, rejection, or rate limit can therefore
lose a notification; the original remains in web chat. The worker exits with
a sanitized diagnostic on any failed attempt and resumes with subsequent
events on restart. Do not rewind the cursor to recover a missed notification.
A successful Bot API reply is not a receipt that the recipient saw it. The
cursor guarantee assumes the same SQLite database is resumed, not restored
from an older backup.

### Test bot checklist

Do not run a real send unless the operator has provided the test bot token,
a sanctioned recipient, and an already accessible HTTPS origin serving the
synthetic test user's chat UI. Do not expose the local mock-user server or use
an imported customer database for this check.

1. Open the test bot conversation as the approved recipient and press **Start**
   if this is a private chat. Inject the variables above for the synthetic
   database, start `just run-telegram`, and wait for `Telegram worker ready`.
2. With the web tab closed, trigger a fresh synthetic urgent-decision flow that
   explicitly supplies notification text and targets its card. Confirm that
   exactly one Telegram message arrives with just the summary and link.
3. Tap the link on the recipient device. Confirm the web UI opens the matching
   message and decision page, not just the chat landing screen. A deep link
   does not grant access; authenticate normally if the deployment requires it.
4. Mark the message read or update the decision, publish a synthetic message
   without notification opt-in, and restart the worker on the same database.
   Confirm none of those actions re-sends the notice. Stop the worker and
   remove the opt-in and token from the environment after the check.

## Assistant profile

On Unix, pass `--profile-git` with an absolute path to a trusted Git executable
(for example, `/usr/bin/git`) to enable the assistant profile in `правила`.
The two preference files share the private Git history beside that user's
SQLite database. Under `Ваши инструкции` and `Что я запомнил`, edits and
restores create new revisions and appear in chat as service messages with an
edit link. With model-backed `--chat-replies`, explicit feedback about general
chat style can also add a learned rule. The offline `synthetic_web` fixture
exercises this path with `отвечай списками`, without model calls.

## Entity profile API


Chat uses its existing `TextPart` for inline entity links. See the
[chat API contract](docs/chat-api.md) for how to pass the part's entity ID
to the profile lookup. The profile response is separate from the chat payload.

The route is read-only and uses the server-selected user's database. It returns
`EntityProfile` (see `web/generated/api.ts`) with a canonical `id` and display
lines `{ text, source }`; `source` is an opaque provenance reference, not a
source body. An absent role, due date, status or waiting note is `null`; absent
facts and related items are empty arrays. An ID without a displayable person
name returns 404; a missing or blank query ID returns 400.

The projection reads one unambiguous `Person` slot. It prefers `position` for
role and uses `role_for_leader` when no position is recorded. Facts come from
allowlisted person fields and short `ProfileFact.text` slots. Related tasks,
mail and requests are selected from one-hop `Assignment.owner` backlinks or
explicit `ProfileLink.target` references in either direction. Related mail and
requests use `ProfileMail` and `ProfileRequest` display slots; importer source
records alone are not links. The read never searches names in message text or
changes memory. A trusted offline writer may record a reviewed mapping using
the original sources; it must not infer identity from a partial name, shared
initial or adjacent topic. The response contains at most twelve short facts;
`related_truncated` indicates the scan exceeded 200 links in either direction.

### Live morning demo (local only)

Run `just chatgpt-login` once, then `just live-morning /path/to/approved.zip`
(or add a port argument). Open the printed loopback URL. The chat starts empty
at 07:59 Moscow time on December 10, 2026. Press **демо: утро** once to run
mail triage and the scheduled morning. This click authorizes sending archive
content to the signed-in ChatGPT provider (`gpt-6.2-sol`); use only an archive
approved for that provider. The normal app has no demo route or button.
Mail effects are local simulations and no outbound notification worker runs.

Each launch imports into a private temporary database. The server logs the
elapsed time through publication and the morning composition call/token totals,
including how many calls reported no usage. These totals exclude preparatory
mail triage. Restart the command for a fresh demo.

For a normal morning after a chronological mail replay, run
`just live-morning-checkpoint /path/to/private-db-copy.sqlite` instead. Use a
fresh, disposable copy of a verified, fully applied replay database with no
previous morning run. This mode retains the replay's pending decisions and
existing tasks, and skips mail import and research. The copy is modified by
the demo; keep the original checkpoint untouched. The same debug button
triggers the scheduled morning on the copy.

To reproduce the regular-day setup, pass `--regular-day` after the private
database path in `just replay-email-ingestion --live-chatgpt ARCHIVE DB --regular-day`.
Use a fresh database under ignored `tmp/`. Onboarding activates the exact
starter versions before the first delivery. Mail triage and internal meeting
moves use local effects. The scheduler checks deadlines at 09:00 Moscow time.
After replay settles, make a private database copy and use the checkpoint command
above. The interactive regular-day checkpoint and published-day commands seed
the copy's clock at 08:30 Moscow time on December 10, 2026. The clock keeps
running across restarts of that copy. If a replay pauses, resume with the same
options and database.

### Shoot from a recorded regular day

Use a private directory under the current worktree’s ignored `tmp/` for the
database, recording, and any exported chat. Set `CYNOSURE_MODEL_RECORD` to a
new JSONL path in that directory and keep it set for both the regular-day mail
command above and `just live-morning-checkpoint`. Use `gpt-6.2-sol` with the
default reasoning configuration for the mail command. Each line contains the
ChatGPT request body, the base64-encoded SSE response or a transport error,
and provider-reported token counts when available. Keep the recording private.

To record the meeting card, run
`just live-morning-checkpoint DB_COPY 0 tmp/demo/meeting.json` with the same
`CYNOSURE_MODEL_RECORD`. Use a complete Cynosure meeting package with an end
time before the shoot. A synthetic package in
`backend/crates/app/tests/fixtures/meeting.json` shows the input format.

For a local live meeting review, provision a fresh owner-only directory
outside the repository or under a linked worktree's ignored `tmp/`. Save
`join.json` there with `platform` (`telemost` or `mts-link`), `link`, `title`,
and RFC 3339 `start` and `end` times. With the prototype meeting worker
image built locally and OpenRouter's developer key in `OPENROUTER_API_KEY`,
run `just join-meeting PRIVATE_DIR SECCOMP.json` using the worker's Chrome
seccomp profile and the configured draft model. Approve the join in the
loopback chat before the scheduled start, allowing for the five-minute undo
window. For immediate operator approval, append `0 --approve` to the recipe.
Have the organizer end the room for everyone. The worker
sends the captured WAV to OpenRouter and saves it under `PRIVATE_DIR/results`.
The meeting plugin publishes a complete package to the existing draft card.

To test a meeting scheduled from chat on a published regular-day checkpoint,
copy the database into a linked worktree's ignored `tmp/` and provision a
private worker directory there. Use `just serve-published-morning-meetings`
with the copy, trusted Git executable, worker directory and Chrome seccomp
profile. This mode uses real wall time. Ask in
chat to join a specific meeting and send a gist. The proposal shows the
one-time date and the steps, and «Да» authorizes that version's join. The
scenario disables itself when the scheduler starts it. After capture, the
gist links to the meeting sheet and quotes verified transcript segments. A
complete package with `no_speech: true` or an empty `segments` array
publishes a short chat notice without calling the model. The worker
uses a one-hour expected duration as a fallback if the room stays open.

### Meeting worker on a separate host

Set `CYNOSURE_MEETING_WORKER_QUEUE` to a private persistent SQLite path and
`CYNOSURE_MEETING_WORKER_TOKEN_FILE` to a protected file containing the
shared bearer token. The worker polls the stand over HTTPS under
`/worker/meetings/`. Set `CYNOSURE_USER_TIME_ZONE` to
the user's IANA zone, or use the default of UTC. To select local Docker for
the primary host, set `CYNOSURE_MEETING_WORKER_SECCOMP` to the Chrome seccomp
profile and provide the local worker image and `OPENROUTER_API_KEY`.

On a stand with chat-authored workflows enabled, ask in chat to join a
specific meeting and send a gist, then approve the one-time proposal.
Invitation copies use the shared remote worker with jobs and results scoped
to each copy generation.
To request a join at startup, set `CYNOSURE_MEETING_INVITATION_FILE` to a
private JSON file with the same fields as `join.json` above. Review the join
request in the primary user's web chat. Starting with the same invitation
resumes the same request. Pending jobs survive a stand restart. An expired heartbeat makes a job
claimable again. The worker uploads transcript and metadata. A complete
package publishes one meeting event, and a partial package is retained for
diagnosis. Chat meeting proposals show real Moscow time even in demo
workspaces. A delay is measured from the request, and «сейчас» joins once
approved. The workspace scheduler uses its own clock and sends real
timestamps to the worker.

### Recording a demo take

For each take, run:

```sh
just demo-shoot ARCHIVE tmp/demo/run.jsonl tmp/demo/meeting.json
```

The loopback launcher creates a fresh disposable database and processes
December 7–9 before it opens the chat. It uses the same debug actions for the
December 10 morning and meeting. Press **демо: утро**, wait for the summary,
then press **демо: протокол**. The demo clock shows the morning at 08:00 MSK
and the draft at 08:05 MSK. The launcher matches complete ChatGPT request bodies
and consumes repeated matches in recorded order. A missing request fails
explicitly. The replay adapter has no credentials or HTTP client. Capture a
new recording when a prompt, response schema, or model input changes.

## Локальный бот для разработки

На ветке `dev` запустите `just dev-bot` (или `just dev-bot PORT`). Нужны
Rust, Bun, just и SSH. Токен только `@cynosure_dev_agent` должен лежать в
игнорируемом `.tg_token_dev` в корне. Рецепт собирает веб и сервер, выбирает
свободные loopback-порты, открывает обратный SSH-туннель через ваш node-2 и
обновляет меню dev-бота на `https://cynosure-dev.amenocturne.space/telegram/`.
На телефоне откройте `@cynosure_dev_agent`, отправьте `/start` и нажмите
«Открыть», затем пишите в чат приложения.

Доступ бота и Mini App разрешён только Telegram ID `462192004`, без кодов
приглашения. Постоянная локальная база — `tmp/dev-bot/workspace.sqlite`;
она создаётся пустой, данные и копии жюри не загружаются. При заданном
`OPENROUTER_API_KEY` используется OpenRouter (`openai/gpt-6.2-sol`), иначе —
локальный ChatGPT login (`just chatgpt-login`, модель `gpt-6.2-sol`).
Выбранный провайдер виден при запуске; `.openrouter_prod` не читается.

Серверная настройка и выделенный ключ управляются соседним репозиторием
`../../vps-config`: каталог `tmp/cynosure-dev-tunnel/` должен содержать
`id_ed25519` и проверенный `known_hosts`. На сервере работает только HTTPS-прокси;
приложение и база остаются на Mac. Ctrl-C останавливает сервер, опрос бота и
туннель. При обрыве SSH запустите рецепт снова. Проверка работающего запуска —
`just check-dev-bot`. Подробнее — [изоляция локального бота](docs/telegram-mini-app.md#local-dev-bot).
