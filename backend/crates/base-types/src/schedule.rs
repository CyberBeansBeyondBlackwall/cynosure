use croner::parser::{CronParser, Seconds, Year};
use cynosure_contract::types::DurationValue;

pub use croner::Cron as ScheduleCron;

/// Parse the scheduler's bounded five-field format, without accessing a clock.
pub fn parse_schedule_cron(expression: &str) -> std::result::Result<ScheduleCron, String> {
    if expression.len() > 256 || expression.split_whitespace().count() != 5 {
        return Err("expected a five-field cron expression of at most 256 bytes".into());
    }
    CronParser::builder()
        .seconds(Seconds::Disallowed)
        .year(Year::Disallowed)
        .build()
        .parse(expression)
        .map_err(|e| format!("invalid cron expression: {e}"))
}

/// Convert the application's supported fixed timer units without a start instant.
pub fn timer_delay_ms(delay: &DurationValue) -> Result<i64, String> {
    let scale = match delay.unit.as_str() {
        "milliseconds" => 1,
        "seconds" => 1_000,
        "minutes" => 60_000,
        "hours" => 3_600_000,
        _ => return Err("unsupported timer unit".into()),
    };
    delay
        .amount
        .as_i64()
        .filter(|n| *n >= 0)
        .and_then(|n| n.checked_mul(scale))
        .ok_or_else(|| "invalid timer delay".into())
}
