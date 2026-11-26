# Cynosure memory store

An append-only history of component changes and entity merges, with a rebuildable
SQLite view for reads. The host opens `MemoryStore` and `SqliteJournal` on the
same absolute file path for each user, and chooses a different file for every
other user. Do not expose the path or store handle to a flow or model. The host
assigns entity IDs and stages immutable raw texts with `put_source`; pass the
resulting source ID to a write. Store an identity match's evidence as a source
when the evidence is needed later. A source ID proves which stored text was
cited, not that a model's inference was correct.

## Flow writes and curated state

Install `store.flow_writer()` with `Executor::with_memory_writer`. A
`Node::MemoryWrite` consumes `source` (Text) and either `entity` (EntityRef)
plus `fields` (the complete registered record) for set, `entity` for remove,
or `from` and `into` (EntityRef) for merge. The component name is part of the
node, not a runtime input. The writer checks the set schema and value against
its frozen catalog, and emits the durable event number on `event`.

Event, invocation receipt, and view update commit together. The executor
checkpoint commits separately. A restart between them must rewire the same
user's database; replay of the same activation returns its prior event without
applying it twice, even if the view has changed since. A different request is
rejected. Invalid writes are errors and do not advance the flow.

Choose the catalog and explicit flow allowlist at initial database setup.
Catalog definitions and allowlist must match on reopen. Leave curated
components off the allowlist. A trusted set of such a component reserves its
identity against ordinary merges (in either direction, including via aliases,
even if the protected component is later removed). Ordinary set/remove cannot
change a curated component. Future tags can use ordinary components for
associations where policy permits, but must use the host-only `apply_trusted`
capability for curated state, curated identity changes, and merge undo. The
host must authorize those changes; the store does not interpret user decisions
or define tag components or statuses.

## Reads and replay

Give Think tools only `store.reader()`. Its synchronous methods return current
canonical entities and components with event, source and time, find entities
by component presence and exact typed attribute equality, follow indexed
links in either direction, search sources and projected text, and retrieve a
source's whole body. Entity reference comparisons and returned component
references use the same alias resolution as links. The reader searches a
literal FTS5 phrase and returns up to the requested limit **per hit type**.
Run these blocking calls off the async executor thread if needed.

Set creates an identity if needed; remove preserves the identity even when it
has no remaining components. Merges require two existing, distinct current
identities. On conflict the destination's entire component and provenance win.
Later writes affect the identity addressed at their point in the replay, using
the original ID in each event. Undo disables the named merge and replays the
entities connected by merges active immediately before undo in sequence order. Later merges apply to
the then-current identities of their recorded endpoints; an already connected
pair is a no-op during replay. Links keep original target IDs internally so
links from unrelated entities need no rewriting after undo. History includes
the addressed ID and its current aliases, with raw payloads (not a reconstructed
snapshot). Sequence is authoritative for ordering, not wall-clock time.

Use the `rebuild-memory` recipe to rebuild the view and both text indexes in
one transaction. This doesn't alter sources, events, invocation receipts, or
channel/checkpoint tables. Rebuild is not a catalog migration.
