//! Durable journal and in-process plugin channels. Directions are from the
//! core's point of view: commands are outbound, events and results inbound.
//!
//! The host opens a [`SqliteJournal`] and uses [`Channels`] to register each
//! plugin at startup, with a stable reader ID and a host-supplied [`Validator`].
//! The host gives each plugin only its own [`PluginEndpoint`], not the journal
//! or the registration handle. Endpoints expose async reads of committed
//! entries; scheduling reads is the caller's responsibility.
//!
//! Read after the durable cursor and acknowledge only a fully handled prefix.
//! Reads do not acknowledge. Use [`CoreReader::advance`] in a transition when
//! acknowledging an entry that changes a checkpoint. Unacknowledged entries
//! may replay; use invocation correlation when deduplicating external effects.

mod endpoints;
mod sqlite;

pub use endpoints::{
    ChannelError, Channels, CoreReader, Inbound, PluginEndpoint, Received, ReceivedCommand,
    Validator,
};
pub use sqlite::{JournalError, SqliteJournal};
