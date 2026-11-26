# Cynosure

Cynosure is a Rust workspace for a manager's assistant. The common types and
semantics live in `backend/crates/contract`; keep the four implementation
crates independent of each other unless an integration explicitly needs
otherwise.

Use only synthetic data in this public repository. Do not commit internal
notes, local configuration, or credentials. Use `tmp/` for local scratch files.
