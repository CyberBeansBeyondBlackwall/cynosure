//! Pure semantic checks for the shared wire contract. The host resolves
//! ports, supplies trusted registrations, and looks up entity components;
//! this crate neither stores entities nor validates whole graphs.

mod compatibility;
mod components;
mod schedule;
mod slots;
pub use schedule::{ScheduleCron, parse_schedule_cron, timer_delay_ms};

pub use compatibility::{edge_is_compatible, value_matches_type};
pub use components::{ComponentCatalog, ComponentError};
pub use slots::{SlotError, SlotResolution};

use time::{OffsetDateTime, format_description::well_known::Rfc3339};

/// Validate an RFC 3339 timestamp with `Z` or an explicit numeric offset.
/// No local time zone is inferred and the original wire value is unchanged.
pub fn timestamp_is_valid(timestamp: &str) -> bool {
    // The parser also accepts a space separator; the wire format uses T/t.
    matches!(timestamp.as_bytes().get(10), Some(b'T' | b't'))
        && OffsetDateTime::parse(timestamp, &Rfc3339).is_ok()
}
