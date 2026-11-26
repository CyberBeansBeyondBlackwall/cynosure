# Cynosure

Cynosure is a manager's assistant designed to run explicit workflows with typed
plugin inputs and outputs. This workspace currently defines the shared contract;
it does not yet include a runnable assistant.

Install a Rust toolchain with rustfmt and Clippy, and install `just`. Run `just`
to build, test, and lint the workspace. Run `cargo doc --workspace --no-deps` to
browse the contract documentation.

| Crate | Responsibility |
| --- | --- |
| `cynosure-contract` | Shared types, provisional flows, approval protocol, journal and Think interfaces |
| `cynosure-base-types` | Base-type semantics and compatibility validation (reserved) |
| `cynosure-plugin-channels` | Durable plugin journal, channels, and registration (reserved) |
| `cynosure-flow-executor` | Execution, approval enforcement, and recovery (reserved) |
| `cynosure-llm-client` | OpenAI-compatible Think adapter (reserved) |

Each reserved crate depends only on the shared contract inside this workspace.
See `crates/contract/tests/fixtures` for synthetic JSON examples. Do not commit
private notes, real datasets, provider responses containing user data, or secrets.
