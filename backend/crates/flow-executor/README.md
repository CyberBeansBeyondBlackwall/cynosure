# Flow executor

Runs a validated flow one durable transition at a time. This crate does not
supply a scheduler, plugin transport, or approval service.

## Host wiring

1. Call `Executor::wire` with a durable `Journal`, a `Think` adapter,
   `Semantics`, and the host's accepted plugin registrations. Use the
   base-types implementation behind `Semantics` for type and component
   validation. The executor checks graph wiring itself, including that each
   input has exactly one source available on the incoming route. Data edges
   require equal schemas; there are no implicit conversions. Trigger inputs
   are separate from data edges that bind later arrivals at the entry node.
2. Use `start` for a fresh, never-reused run ID. Plugin triggers consume the
   next matching **unscoped** envelope for a stable, host-selected reader, in
   the same commit as the new run. The host must handle irrelevant or invalid
   entries at the head of that trigger reader before retrying. A scheduled
   tick is already validated by the host and supplies no inputs.
3. On startup use `runs` and `status` to recover, then drive `poll` with your
   UTC Unix millisecond clock. Poll while `Step.progressed` is true and arrange
   wakeups for new inbound envelopes, approval decisions, and timer deadlines.
   Event waits match buffered, **run-scoped** notifications by plugin, event
   name and run ID. These are notifications, not replies to individual wait
   activations. Separate run readers for results and events consume each stream
   in order without interfering with other readers. The executor reserves the
   `flow-executor/` reader prefix.
4. Authenticate plugin identities before appending inbound messages. Plugins
   read only committed outbound commands. A successful result can advance the
   run only if it matches the pending run, invocation and plugin and its
   outputs validate. Matching invalid replies and explicit plugin failures
   end the run as failed; invalid model output or a model error leaves its
   activation ready for a host-managed retry.

## Approval

A registered policy cannot be disabled by a flow, and a flow may add a gate.
Keep the separate `ApprovalIngress` handle only in trusted host code: the host
must authenticate the approver and authorize them for the exact request it
presented. Present only a committed `Status::AwaitingApproval` request. Keep
that snapshot and pass it to `ApprovalIngress::decide` with the verdict; do
not reconstruct the presented request from the reply payload or from current
entity data. `Applied` means the decision is durable. `Ignored` means the
exact request is no longer pending (or never was). On a conflict or a storage
error, reload before retrying. Immediate denial terminates the run without dispatch.

For a reversible decision, call `ApprovalIngress::grace` instead of `decide`.
It records `Status::ApprovalGrace` without publishing a command. `approved:
false` represents a rejection that can still be reopened before `due_ms`.
Use the same trusted clock for ingress and `poll`, and arrange to poll at or
after `due_ms`, including after restart. Expiry atomically records the final
verdict and either publishes the frozen command or terminates the run as
`Denied`. `decide` cannot settle a grace wait early.

`ApprovalIngress::revise` takes the exact presented snapshot. Use `None` to
reopen a grace wait before its deadline or `Some(bindings)` to validate and
freeze a complete trusted proposal for an awaiting or unexpired grace wait.
Both produce a fresh invocation and require a new decision, even if reopened
unchanged. Neither publishes a command. A stale request or an expired grace
wait cannot be reopened or edited.

At presentation, `Semantics::freeze_for_approval` must provide typed inputs
that pin the entire effect, including actual recipients and any defaulted or
entity-derived fields. Render those frozen inputs to the approver. Dispatch
must use the frozen values or an immutable reference to them; it must not
re-resolve mutable aliases. If your capability cannot express the pinned
operation in its registered bindings, the adapter must reject the request.
A changed action needs a new invocation and approval. The executor compares
and dispatches the exact stored request, not a newly resolved action; it cannot
verify that a plugin or approval UI honors this adapter contract.

## Recovery limits

The journal must atomically apply checkpoint, cursor and outbox changes. The
executor refuses to resume when an accepted registration used in the run differs
from its saved descriptor. There is no live policy migration; the host must
retire old executor handles when registrations change. Serialize polling for a
run where possible: concurrent polls can duplicate model calls before either
commits, even though only one transition wins. A crash can also repeat a model
call using the same invocation. Plugins should deduplicate effects using the
invocation reference; this crate does not guarantee exactly-once effects.
Checkpoint contents are private, with no migration or compaction API.

## Static admission for authored workflows

Call the pure checker before accepting a draft into history, trying it, or
showing it for enablement. It does not perform I/O or grant permission to run.
This layer adds authoring policy to the structural checks shared with the live
planner. Existing built-in flows still use `Executor::validate_flow`/`start`;
those calls do **not** replace authoring admission.

```rust
use cynosure_flow_executor::checker::{Registry, check_flow, check_json};

let document = r#"{
  "trigger": {"kind": "manual"}, "entry": "choose",
  "nodes": {
    "choose": {"kind": "tag_branch", "variants": {"finish": null, "wait": {"kind": "text"}}},
    "done": {"kind": "timer", "delay": {"amount": 0, "unit": "seconds"}},
    "pause": {"kind": "timer", "delay": {"amount": 1, "unit": "seconds"}}
  },
  "control_edges": {
    "finish": {"from": "choose", "to": "done", "route": {"tag": "finish"}},
    "wait": {"from": "choose", "to": "pause", "route": {"tag": "wait"}}
  },
  "data_edges": []
}"#;
let registry = Registry::default(); // core-only graph; no plugin capabilities
let checked = check_json(document, &registry).unwrap();
assert!(checked.nodes["done"].terminal);
assert!(checked.nodes["choose"].inputs.contains_key("condition"));
let checked_again = check_flow(checked.flow, &registry).unwrap();
assert_eq!(checked_again.nodes.len(), 3);
```

`check_json(&str, &Registry)` is the entry point for raw author input. It
rejects duplicate and unknown fields and noncanonical representations; parsing
into a permissive `Flow` first would throw away that evidence. It accepts at
most 256 KiB and one JSON document; both functions limit graphs to 256 nodes
and 2,048 edges of each kind. `check_flow(Flow, &Registry)` is for already
constructed typed data. Success returns a serializable `CheckedFlow`: the graph,
per-node port schemas, approval and wait information, terminal flags, plugin
trigger payload schema (manual starts use the entry node's input ports), and
slot checks that must wait for real data. `tag_branch` selects by tag; it
neither extracts payloads nor coerces them. A Bool `branch` still uses the
string routes `"true"` and `"false"`. Any node may carry an optional `title`, a
short step name in the user's words for the scenario graph; when present it must
be one non-empty plain line of at most 60 characters without markup or links
(`invalid_title`). Titles never change what runs.

Failure returns the first deterministic `Diagnostic`, not a list of cascading
errors. Its `pointer` is an RFC 6901 JSON Pointer (empty for the document root).
For a missing enum route it points to the branch node, since no missing edge
exists to point to. For example, removing the `wait` edge from the graph above
returns `code: "missing_routes"`, `node: "choose"`, `field: "control_edges"`,
`pointer: "/nodes/choose"`, a message naming the missing route, and a repair hint.
Use `code` in consumers rather than parsing message prose.

### What the host must supply

- Build `Registry.plugins` and `Registry.components` from the same trusted
  installation the executor will use. Key `plugins` by plugin ID. For each
  capability that may be used by authors, insert a `Capability` keyed by its
  exact `NodeKey` into `Registry.capabilities`. An installed plugin that has
  not been reviewed for authoring is not implicitly allowed. Populate the
  metadata from handler behavior, not from the model, user request, node
  labels, or the flow document. Treat any capability that *could* affect money
  or budgets, personnel, customer commitments, or mail to leadership as
  protected. Protected capabilities require trusted `CapabilityApproval::Required`
  and `approval_supported: true`. That requires a host that freezes and presents
  the actual invocation, not a branch that says it was approved. The author
  can request extra approval on a supported capability, not remove registered
  approval or compensate for missing protected policy. Core slot writes have
  no reviewed authoring policy and are rejected.
- Set `wait` only when the handler cannot continue without a real interruptible
  human reply, event or positive timer. An ordinary async plugin call or model
  call is not a wait. The core also recognizes its own event waits, positive
  timers and per-invocation approval gates. Every structural cycle must cross
  a wait, and every node must have a control path to a terminal. Neither
  guarantee predicts that a human or event will respond or that a branch will
  ever choose its exit.
- Optionally supply `slot_facts` for the exact candidate graph. Each entry must
  be a complete slot snapshot valid for **all** possible entity references from
  the indicated manual port, event trigger, or node output; never reuse a fact
  across a graph edit or infer one from a sample. With no such fact, the
  checker verifies the nominal type, slot command support and selector, and
  returns `deferred_slot_checks` rather than asserting existence or uniqueness.
  The executor still resolves and checks each concrete entity on invocation.

Write consumers should check the raw candidate before committing. Try should
check the selected version against current trusted metadata, supply and validate
actual event or manual values, and isolate effectful handlers independently.
Propose should render the checked graph and bind any enablement to the exact
reviewed revision; `CheckedFlow` is not an approval receipt. Recheck against
current metadata on admission to execution. The checker does not install a
schedule or route events, predict future cron occurrences, guarantee provider
schema support, validate live handler/approver availability, or replace the
runtime's per-invocation validation and approval.
