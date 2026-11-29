default: build test lint check-api-types

build:
    cargo build --manifest-path backend/Cargo.toml --workspace --locked


test:
    cargo test --manifest-path backend/Cargo.toml --workspace --locked
    just test-dev-bot

test-dev-bot:
    bun --no-env-file test scripts/dev-bot.test.js

# Verify an already running dev tunnel with signed sessions and a mocked /start.
check-dev-bot origin="https://cynosure-dev.amenocturne.space":
    bun --no-env-file scripts/dev-bot-smoke.js {{quote(origin)}}

# Local allowlisted dev bot, HTTPS Mini App, and live model; Ctrl-C stops all children.
dev-bot port="0": build-web build
    bun --no-env-file scripts/dev-bot.js {{quote(port)}}

lint:
    cargo fmt --manifest-path backend/Cargo.toml --all --check
    cargo clippy --manifest-path backend/Cargo.toml --workspace --all-targets --locked -- -D warnings

fmt:
    cargo fmt --manifest-path backend/Cargo.toml --all

fix:
    cargo clippy --manifest-path backend/Cargo.toml --fix --workspace --all-targets --locked --allow-dirty
    cargo fmt --manifest-path backend/Cargo.toml --all

rebuild-memory db:
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-memory-store -- rebuild {{quote(db)}}

serve *args:
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app -- {{args}}

chatgpt-login:
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app -- chatgpt-login

api-types:
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app -- api-types --write web/generated/api.ts

check-api-types:
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app -- api-types --check web/generated/api.ts

# Stage a private demo archive locally; does not start the server.
import-demo archive db:
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app -- import-demo {{quote(archive)}} --db {{quote(db)}}

setup-web:
    cd web && bun install --frozen-lockfile

build-web: setup-web
    cd web && bun run build

check-web: setup-web
    cd web && bun run check && bun run test

serve-web-synthetic port="0": build-web
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app --example synthetic_web -- {{quote(port)}}

setup-web-browser: setup-web
    cd web && bun x --no-install playwright install chromium

test-web-browser url: setup-web
    cd web && CYNOSURE_SYNTHETIC_WEB_URL={{quote(url)}} bun x --no-install playwright test

# Explicit human opt-in; requires prior ChatGPT login and approved data use.
eval-email-triage opt_in archive:
    cargo run --manifest-path backend/Cargo.toml --quiet --locked -p cynosure-app -- eval-email-triage {{quote(opt_in)}} {{quote(archive)}}

# Chronological ingestion replay; explicit opt-in on an approved archive.
replay-email-ingestion opt_in archive="" db="" option="" frontier="":
    cargo run --manifest-path backend/Cargo.toml --quiet --locked -p cynosure-app --example replay_email_ingestion -- {{quote(opt_in)}} {{ if opt_in == "--help" { "" } else { quote(archive) + " --db " + quote(db) } }} {{ if option == "" { "" } else { quote(option) } }} {{ if frontier == "" { "" } else { quote(frontier) } }}

# Explicit local-only draft-review demo; no model or sending capability.
serve-web-ask-demo opt_in db entity zone port case: build-web
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app --example web_ask_demo -- {{quote(opt_in)}} {{quote(db)}} {{quote(entity)}} {{quote(zone)}} {{quote(port)}} {{quote(case)}}

# Replay a morning digest offline on a private, already imported database.
serve-morning-digest opt_in db zone cron configure_at replay_at port draft="": build-web
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app --example morning_digest -- {{quote(opt_in)}} {{quote(db)}} {{quote(zone)}} {{quote(cron)}} {{quote(configure_at)}} {{quote(replay_at)}} {{quote(port)}} {{ if draft == "" { "" } else { quote(draft) } }}

# Standalone opt-in worker; configuration is read only from the environment.
run-telegram:
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app --example telegram_notifications

# Stage a fresh private archive-backed morning, then serve it on loopback.
serve-chat-reference archive scenario port="0": build-web
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app --example chat_reference_preview -- --offline {{quote(archive)}} {{quote(scenario)}} {{quote(port)}}

# Check the private morning and both decisions without starting a listener.
check-chat-reference archive scenario:
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app --example chat_reference_preview -- --check {{quote(archive)}} {{quote(scenario)}}

# Explicit local human opt-in on an approved archive. Requires ChatGPT login.
accept-chat-workflow opt_in archive="" git="" request="" matching_id="" other_id="":
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app --example chat_workflow_acceptance -- {{quote(opt_in)}} {{ if opt_in == "--help" { "" } else { quote(archive) + " " + quote(git) + " " + quote(request) + " " + quote(matching_id) + " " + quote(other_id) } }}

# Local browser fixture: one pending scenario, no model or external effects.
serve-scenario-synthetic port="0": build-web
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app --example scenario_web -- {{quote(port)}}

# Explicit local ChatGPT opt-in; nothing is sent until the demo button is pressed.
live-morning archive port="0": build-web
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app --example live_morning -- {{quote(archive)}} {{quote(port)}}

live-morning-checkpoint db port="0" meeting="": build-web
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app --example live_morning -- --checkpoint {{quote(db)}} {{quote(port)}} {{ if meeting == "" { "" } else { quote(meeting) } }}

# Reopen a published regular-day checkpoint on loopback without a model.
serve-published-morning db port="0": build-web
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app --example live_morning -- --published {{quote(db)}} {{quote(port)}}

# Live ChatGPT chat on an approved private copy of the published regular day.
serve-published-morning-live db git port="0": build-web
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app --example live_morning -- --published-live {{quote(db)}} {{quote(git)}} {{quote(port)}}

# Serve a published regular-day copy with live chat and scheduled meeting capture.
serve-published-morning-meetings db git directory seccomp port="0": build-web
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app --example live_morning -- --published-meetings {{quote(db)}} {{quote(git)}} {{quote(port)}} {{quote(directory)}} {{quote(seccomp)}}

# Serve a complete meeting package in local web chat using the configured model.
ingest-meeting meeting port="0": build-web
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app --example ingest_meeting -- {{quote(meeting)}} {{quote(port)}}

# Approve and review a captured meeting in local web chat using OpenRouter transcription.
join-meeting directory seccomp port="0" approval="": build-web
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app --example join_meeting -- {{quote(directory)}} {{quote(seccomp)}} {{quote(port)}} {{ if approval == "" { "" } else { quote(approval) } }}

# Freeze a private regular-day database after publishing the 10 December digest.
jury-snapshot replay output:
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app -- jury-snapshot {{quote(replay)}} {{quote(output)}}

# Fresh private DB, historical mail, and debug actions supplied by one recording.
demo-shoot archive recording meeting port="0": build-web
    cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app --example live_morning -- --shoot {{quote(archive)}} {{quote(recording)}} {{quote(port)}} {{quote(meeting)}}
