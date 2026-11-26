//! Host-provided time, not part of the flow authoring format or checkpoint data.

pub trait Clock: Send + Sync {
    /// Current wall-clock time in UTC milliseconds since the Unix epoch.
    fn now_ms(&self) -> i64;
}
