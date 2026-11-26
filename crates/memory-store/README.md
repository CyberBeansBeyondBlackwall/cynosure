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
change a curated component. Keep the generic `apply_trusted` API in the host.
Tags and uncertain matches use the separate capabilities below; even the
generic trusted API cannot forge their components or merge their identities.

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

## Tags and structure questions

Before opening a **new** database, call
`register_structure_components(&mut catalog)`. This registers `memory.Tag`,
`memory.TagMarks`, and `memory.UncertainMatch`, not any initial tags or tag
hierarchy. Use the same schemas and flow allowlist on every reopen; the three
structure components cannot be flow-writable. Existing databases with no tag
schemas still open with their original catalog. For those databases the
structure readers return empty results, and the write capabilities are
unavailable. Enabling tags on an existing no-tag database would require an
explicit migration; none is provided.

- Give the agent-facing adapter `store.proposal_writer()`, not the store, its
  path, or the curator. Use `propose_tag` with a fresh host-issued ID and a
  free-form label, and `associate` to add an existing phantom or approved tag
  to an existing ordinary entity. `propose_match` records a separate question
  with references to two existing ordinary entities. Cite an immutable source
  with the grounds for the proposal. The store validates references and source
  existence, not the truth of the evidence.
- Give the Think adapter only `store.reader()`. Its tag search uses
  `find_tagged(&tag_id, approved_only, after, limit)` with a tag entity ID or
  synonym ID. It returns distinct canonical entity IDs in ID order; `after`
  is an exclusive result ID. `true` resolves only to approved tags, and both
  modes omit rejected tags. Think always uses `approved_only = true`.
  Rejected marks remain in history and component references as evidence.
  The query is synchronous like the other reads.
- For a structure summary call `reader.open_questions(0, limit)`. Each item
  has typed choices, the proposal event, and an evidence source ID resolvable
  with `reader.source`. Phantom choices are approve/reject; uncertain match
  choices are confirm (merge the displayed pair) or keep separate. For a
  synonym, use `reader.synonym_choice(&approve_choice, &approved_tag_id)` and
  show the returned endpoints before confirming. Paginate within a summary
  with the last proposal event; start from zero for a new summary, since undo
  can reopen an older question.
- Retain the exact displayed `CurationChoice` server-side, on the same opened
  store instance, and bind its UI action to the authenticated user. Only the
  authenticated host handler should get `store.curator()` and pass the choice
  plus a recorded user decision source to `decide`. Do not reconstruct the
  choice from fresh state on click. The store rechecks status, identity and
  event revisions in the write transaction; a stale or already answered
  choice fails without writing and must be refreshed. Choices are in-memory
  values, not persistent UI tokens. Restarting the host requires refreshing
  any displayed choices.

Proposals, marks and decisions all use the memory ledger. A tag mark stores
its original target ID even when that ID is a synonym; lookups resolve the
current canonical target. `curator.undo_tag_merge(source, merge_event)`
undoes only that merge and restores the original references without rewriting
mark events. Ordinary entity merges take the union of their marks, rather
than dropping the source's marks on a component conflict. The projected marks
component's provenance is the latest association event; history retains each
individual association. Generic merges cannot combine a pending or
keep-separate pair, including via aliases. Confirming a match writes the
ordinary merge and its resolution together; generic host undo of that merge
reverses the identity change but retains the record of the user's answer.
