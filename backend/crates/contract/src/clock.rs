//! Host-provided time, not part of the flow authoring format or checkpoint data.

pub trait Clock: Send + Sync {
    /// Current time on this clock in UTC milliseconds since the Unix epoch.
    fn now_ms(&self) -> i64;

    /// Difference between this clock and its underlying real clock.
    fn offset_ms(&self) -> i64 {
        0
    }
}
