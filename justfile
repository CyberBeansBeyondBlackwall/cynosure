default: build test lint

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
