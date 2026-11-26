//! Durable message streams and executor checkpoints. The channel crate
//! implements storage; the executor owns the checkpoint contents. These APIs
//! are for trusted host code, not for untrusted plugins or flow authors.
//!
//! # Recovery and atomic publication
//!
//! Persist a transition (including waiting phase and invocation correlation),
//! its outbound commands, and any input acknowledgments in one durable
//! transaction using [`Journal::commit`]. On a crash, either all of the
//! transition is visible or none is. Publish to plugin consumers only from
//! the committed stream. If the caller is interrupted before it learns the
//! outcome, reload the checkpoint and cursor rather than append blindly.
//!
//! # Independent readers
//!
//! A cursor belongs to a stable `(reader, plugin, direction)` key and records
//! the last acknowledged sequence. Absence means zero; committed messages
//! have strictly increasing positive sequence numbers within their stream.
//! Reading neither acknowledges nor removes entries. After restart, resume
//! with an exclusive read after the saved cursor. Process each reader's
//! stream in order and acknowledge only a fully handled prefix, including
//! entries deliberately classified as irrelevant; never skip a pending entry
//! just because a later one matched a run. Readers advance independently.
//!
//! A read not yet acknowledged may replay. A checkpoint and cursor committed
//! together prevent replay of an already applied transition, but do not make
//! external effects exactly-once. Plugins should use invocation correlation
//! to deduplicate command effects where possible.

use serde::{Deserialize, Serialize};

use crate::{
    ContractFuture,
    channel::{Envelope, InvocationRef, Payload, RunId, StreamKey},
    plugin::NodeKey,
    types::Bindings,
};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CursorKey {
    pub reader: String,
    pub stream: StreamKey,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorAdvance {
    pub key: CursorKey,
    /// Only advance if the current durable cursor equals this value.
    pub expected: u64,
    /// An existing sequence on this stream, strictly greater than `expected`.
    pub through: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub run: RunId,
    pub revision: u64,
    /// Opaque to storage. The executor persists enough to resume the same
    /// flow, including active invocations, bound inputs and pending waits.
    pub state: serde_json::Value,
}

/// A command to append to its owner's outbound stream in a run transition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundCommand {
    pub invocation: InvocationRef,
    pub node: NodeKey,
    pub inputs: Bindings,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transition {
    pub run: RunId,
    /// `None` creates a new checkpoint at revision 1. Otherwise only replace
    /// the matching revision, incrementing it by one.
    pub expected_revision: Option<u64>,
    pub state: serde_json::Value,
    /// Every command must belong to this run. The journal assigns sequences
    /// and appends these in the supplied order within each affected stream.
    pub outbox: Vec<OutboundCommand>,
    /// At most one advance per cursor key; may include an input event that
    /// triggered a newly created run, or a result that unblocked this one.
    pub cursors: Vec<CursorAdvance>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitOutcome {
    Committed { revision: u64 },
    Conflict,
}

pub trait Journal: Send + Sync {
    /// Append an inbound result or event. Outbound commands must use
    /// [`Self::commit`]. Return only after the envelope is durable.
    fn append(&self, stream: StreamKey, payload: Payload) -> ContractFuture<'_, Envelope>;

    /// Read up to `limit` committed envelopes in ascending sequence order,
    /// strictly after `after`, without changing any cursor.
    fn read_after(
        &self,
        stream: StreamKey,
        after: u64,
        limit: usize,
    ) -> ContractFuture<'_, Vec<Envelope>>;

    fn cursor(&self, key: CursorKey) -> ContractFuture<'_, u64>;

    /// Standalone acknowledgment when not applying a checkpoint transition.
    /// `false` means the expected cursor did not match; nothing changed.
    fn advance_cursor(&self, advance: CursorAdvance) -> ContractFuture<'_, bool>;

    fn load_checkpoint(&self, run: RunId) -> ContractFuture<'_, Option<Checkpoint>>;

    /// List the runs with checkpoints, so the executor can recover on startup
    /// without knowing which runs existed before the crash.
    fn checkpoint_runs(&self) -> ContractFuture<'_, Vec<RunId>>;

    /// Atomically compare the checkpoint revision and expected cursor values,
    /// then update the checkpoint, append the outbox, and advance the cursors.
    /// A mismatch returns `Conflict` with none of those changes. Invalid
    /// transitions return an error and must not partially apply. Success is
    /// durable before returning. A storage error with unknown commit status
    /// also requires reloading before retrying.
    fn commit(&self, transition: Transition) -> ContractFuture<'_, CommitOutcome>;
}
