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
error, reload before retrying. Denial terminates the run without dispatch.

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
