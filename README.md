# Cynosure

Cynosure is a manager's assistant designed to run explicit workflows with typed
plugin inputs and outputs. This workspace implements core components but does not yet include a runnable
assistant.

Install a Rust toolchain with rustfmt and Clippy, and install `just`. Run `just`
to build, test, and lint the workspace. Run `cargo doc --workspace --no-deps` to
browse the contract documentation.

| Crate | Responsibility |
| --- | --- |
| `cynosure-contract` | Shared types, provisional flows, approval protocol, journal and Think interfaces |
| `cynosure-base-types` | Base-type semantics and compatibility validation |
| `cynosure-plugin-channels` | Durable plugin journal, channels, and registration |
| `cynosure-flow-executor` | Execution, approval enforcement, and recovery |
| `cynosure-llm-client` | OpenAI-compatible Think adapter |
| [`cynosure-memory-store`](crates/memory-store/README.md) | User-scoped memory journal, projection, and read APIs |

See `crates/contract/tests/fixtures` for synthetic JSON examples. Do not commit
private notes, real datasets, provider responses containing user data, or secrets.

Run the local application with `just serve`; see [the app README](crates/app/README.md)
for launch options, browser API and importer integration.
