default: build test lint check-api-types

build:
    cargo build --workspace --locked


test:
    cargo test --workspace --locked

lint:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets --locked -- -D warnings

fmt:
    cargo fmt --all

fix:
    cargo clippy --fix --workspace --all-targets --locked --allow-dirty
    cargo fmt --all

rebuild-memory db:
    cargo run --locked -p cynosure-memory-store -- rebuild {{quote(db)}}

serve *args:
    cargo run --locked -p cynosure-app -- {{args}}

chatgpt-login:
    cargo run --locked -p cynosure-app -- chatgpt-login

api-types:
    cargo run --locked -p cynosure-app -- api-types --write web/generated/api.ts

check-api-types:
    cargo run --locked -p cynosure-app -- api-types --check web/generated/api.ts

# Stage a private demo archive locally; does not start the server.
import-demo archive db:
    cargo run --locked -p cynosure-app -- import-demo {{quote(archive)}} --db {{quote(db)}}

setup-web:
    cd web && bun install --frozen-lockfile

build-web: setup-web
    cd web && bun run build

check-web: setup-web
    cd web && bun run check && bun run test

serve-web-synthetic port="0": build-web
    cargo run --locked -p cynosure-app --example synthetic_web -- {{quote(port)}}

setup-web-browser: setup-web
    cd web && bun x --no-install playwright install chromium

test-web-browser url: setup-web
    cd web && CYNOSURE_SYNTHETIC_WEB_URL={{quote(url)}} bun x --no-install playwright test

# Explicit human opt-in; requires prior ChatGPT login and approved data use.
eval-email-triage opt_in archive:
    cargo run --quiet --locked -p cynosure-app -- eval-email-triage {{quote(opt_in)}} {{quote(archive)}}
