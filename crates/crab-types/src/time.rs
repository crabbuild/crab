//! Shared time-format contracts.

use std::time::{SystemTime, UNIX_EPOCH};

/// A timestamp cannot be represented by Crab's epoch-based RFC 3339 contract.
#[derive(Debug)]
pub enum TimestampError {
    /// The system clock precedes the Unix epoch.
    BeforeEpoch(std::time::SystemTimeError),
    /// The timestamp is later than 9999-12-31T23:59:59.999Z.
    OutOfRange,
}

impl std::fmt::Display for TimestampError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BeforeEpoch(_) => f.write_str("timestamp precedes the Unix epoch"),
            Self::OutOfRange => f.write_str("timestamp exceeds the RFC 3339 year range"),
        }
    }
}

impl std::error::Error for TimestampError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::BeforeEpoch(source) => Some(source),
            Self::OutOfRange => None,
        }
    }
}

/// Returns the current wall-clock time as RFC 3339 UTC with millisecond precision.
///
/// Returns an error when the clock is before the Unix epoch or beyond year 9999.
pub fn now_rfc3339_millis() -> Result<String, TimestampError> {
    from_system_time(SystemTime::now())
}

/// Formats a system time as RFC 3339 UTC, truncating sub-millisecond precision.
///
/// Returns an error for times before the Unix epoch or beyond year 9999.
pub fn from_system_time(time: SystemTime) -> Result<String, TimestampError> {
    let duration = time
        .duration_since(UNIX_EPOCH)
        .map_err(TimestampError::BeforeEpoch)?;
    let millis = u64::try_from(duration.as_millis()).map_err(|_| TimestampError::OutOfRange)?;
    from_epoch_millis(millis)
}

/// Formats Unix epoch milliseconds as RFC 3339 UTC with millisecond precision.
///
/// Returns an error for values above 253402300799999 (the end of year 9999).
pub fn from_epoch_millis(total_ms: u64) -> Result<String, TimestampError> {
    // Validate before the calendar arithmetic narrows the day count. Wider years
    // are not RFC 3339 and must never enter persisted manifests as valid dates.
    if total_ms > 253_402_300_799_999 {
        return Err(TimestampError::OutOfRange);
    }
    let secs = (total_ms / 1000) as i64;
    let millis = (total_ms % 1000) as u32;
    let (year, month, day, hour, min, sec) = epoch_secs_to_utc(secs);
    Ok(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}.{millis:03}Z"
    ))
}

fn epoch_secs_to_utc(secs: i64) -> (i32, u32, u32, u32, u32, u32) {
    let day_secs = secs.rem_euclid(86_400) as u32;
    let hour = day_secs / 3600;
    let min = (day_secs % 3600) / 60;
    let sec = day_secs % 60;

    let days = (secs.div_euclid(86_400) + 719_468) as u32;
    let era = days / 146_097;
    let doe = days - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };

    (y as i32, m, d, hour, min, sec)
}

#[cfg(test)]
#[path = "time_tests.rs"]
mod tests;
