# Cynosure memory store

Source-backed named slots for one user's SQLite database. The slot key is
`(canonical entity, exact name)`; the nominal type is an attribute, so
`corporate: Contact` and `personal: Contact` can coexist. Values are full typed
`Value`s, not just record fields. Open the store and channel journal on the
same absolute path per user. Do not expose the store or path to flows or models.

## Writing and identity

- Stage immutable evidence with `put_source`. Source IDs and entity UUIDs have
  separate roles. A source shows which stored text was cited, not whether an
  inference was correct.
- Give the executor `store.slot_writer()` as a `SlotWriter`. A source-backed
  `Create` returns the store-minted UUID and event. Set and Remove require a
  materialized identity and cannot change an occupied name's type in place.
  Replay of the identical invocation returns the original receipt, including
  the raw UUID; a different request or source fails. A failed write does not
  consume the invocation. SQLite writes run off the caller's async thread.
- Trusted import or triage code calls `reserve_entity(namespace, key)` to get
  a stable store-minted UUID. A reservation alone is not an entity, has no
  event, and cannot be targeted by a flow. `apply_trusted_slot` with a first
  Set materializes it and records the source on that event. A trusted Set
  may also reference another reserved UUID before it is materialized. Use a
  stable namespace specific to the importer or identity owner and keep keys
  and source IDs separate.
- Built-in primitives and explicitly allowlisted registered record types are
  flow-writable. The catalog and record allowlist must match on reopen.
  A trusted write of a non-flow type protects that identity against flow
  merges, including via aliases and after removal. Neither ordinary nor
  generic trusted writes can use the reserved structure names **or** types;
  structural identities and curation use the separate capabilities below.

## Reading, finding and tracing provenance

`MemoryReader` is synchronous; run its queries off the async executor thread
when appropriate. `slot_entity` returns a canonical snapshot with event,
source and time on each slot. Use `lookup_slot` with a `SlotSelector` for
an exact name and type or for all names of a type: no match is missing and
multiple unnamed matches are ambiguous. `read_slot` checks a `SlotReadSpec`
and wraps a single result in `Optional`; it does not choose among candidates.

Use `slot_name_counts(type_id, limit)` to suggest reuse: it counts current
canonical slots, ordered by descending use then exact name. Use `find_slots`
for type presence, optional exact names and optional exact typed values.
Use `find_slots_with_fields` for typed top-level record-field matches;
all filters must match, but an unnamed filter can match any slot of its type.
Results are distinct canonical IDs; page with the last ID as `after`.
`search_slots` searches a literal FTS5 phrase in source text and slot text
(including nested text), with a separate limit per hit type. `slot_links` and
`slot_backlinks` report typed links keyed by slot name. Live reads and typed
filter comparisons resolve references recursively; storage keeps raw IDs.

Trace a hit or current slot with `slot_event(event_id)` and `source(source_id)`.
`slot_history` pages by event sequence over the addressed identity and its
current aliases. The event exposes original endpoints, invocation, source,
time and serialized before/after slot deltas as actually committed. Delta
versions carry the previous/new writing event IDs, and their raw references
are not rewritten after a later merge. Event sequence, not wall-clock time,
is authoritative for ordering.

## Replay and database format

There is one event ledger and one slot projection. Merges preserve the
entire destination slot and its provenance on exact name collision, even
when the types differ. Noncolliding slots move intact; TagMarks is the one
purpose-built union. Undo disables a merge and replays the previously
connected identities using each event's raw ID. Later Set events follow their
recorded endpoint; a later typed Remove does not delete a different type
that becomes visible at the same name after undo. References from unrelated
entities need no rewriting. `undo_merge` is host-only; tag-merge undo requires
the curator. Full rebuild only regenerates the projection and FTS indexes,
not UUID allocations, sources, event deltas, receipts or channel data.

The old component-keyed DB format is not migrated; open a fresh database.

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
  path, or the curator. Use `propose_tag` with a fresh store-reserved UUID and a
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
  Use `approved_tags` or `phantom_tags` to list reusable canonical tags and
  labels, excluding rejected and synonym IDs. Rejected marks remain in
  history and slot references as evidence.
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

## Staging adapters to retire

The old writer and reader shapes adapt the same named-slot storage; they do
not create another projection. A legacy record uses its type ID as its slot
name. Only these staging write adapters accept caller-assigned non-UUID IDs.
The legacy entity/find/history views are record-shaped and are not a way to
inspect arbitrary named slots. Replace these existing call sites:

| Adapter | Downstream sites at the staging base |
| --- | --- |
| `flow_writer`, component requirements | `crates/app/src/host.rs:166,287`; `crates/flow-executor/src/lib.rs:152,206,216,399,442,455,498` contain the legacy writer dispatch and host requirements. |
| `apply_trusted`, `TrustedChange` | `crates/app/src/demo_import.rs:278,324`; `crates/app/src/demo_import/tests.rs:99,199`; `crates/app/examples/synthetic_web.rs:51`; `crates/app/tests/http.rs:267`; `crates/llm-client/examples/support/mod.rs:71`; `crates/llm-client/tests/memory_think.rs:288`. |
| `entity`, `find`, `history`, `links`, `backlinks`, `search` and legacy result/filter structs | `crates/app/src/triage.rs:288,291`; `crates/app/src/triage/evaluation/tests.rs:71,95`; `crates/app/src/web/memory.rs:68,72,76`; `crates/app/src/demo_import/tests.rs:48,95,97`; `crates/llm-client/src/tools.rs:105,137,143–145`; `crates/llm-client/tests/memory_think.rs:239`. |
| Caller-assigned proposal IDs (keep proposal and curation APIs) | `crates/app/examples/synthetic_web.rs:62,72`; `crates/app/tests/http.rs:281`; `crates/llm-client/examples/memory_think_smoke.rs:16`; `crates/llm-client/tests/memory_think.rs:230`. |

In this crate, `tests/flow.rs`, `tests/store.rs` and `tests/structure.rs` still exercise
legacy adapters; migrate their fixtures and assertions when deleting the old
surface. `tests/named_slots.rs` uses the new path directly.
