//! Wall-clock timestamps and interruptible worker waits.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Returns Unix epoch seconds, or zero if the system clock predates the epoch.
pub fn now_epoch() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs_f64())
        .unwrap_or(0.0)
}

/// Converts a day count since the Unix epoch into a civil date.
pub(crate) fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

/// Formats an epoch second as an ISO 8601 UTC timestamp with milliseconds.
pub(crate) fn iso_utc(epoch: f64) -> String {
    let mut secs = epoch.floor() as i64;
    // Rounding can produce 1000 ms; carry it into the seconds instead of
    // wrapping back to .000 of the previous second.
    let mut millis = ((epoch - secs as f64) * 1000.0).round() as i64;
    if millis >= 1000 {
        millis -= 1000;
        secs += 1;
    }
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// The UTC calendar date (`YYYY-MM-DD`) of an epoch second.
pub(crate) fn date_utc(epoch: f64) -> String {
    let days = (epoch.floor() as i64).div_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Sleeps in short slices so a stop request is acted on quickly.
pub fn sleep_until(stop: &AtomicBool, total: Duration) {
    let step = Duration::from_millis(100);
    let mut left = total;
    while left > Duration::ZERO {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let slice = step.min(left);
        std::thread::sleep(slice);
        left -= slice;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_from_days_handles_epoch_negatives_and_leap_centuries() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        assert_eq!(civil_from_days(-719_468), (0, 3, 1));
        // 2000 is a leap year (divisible by 400), 1900 and 2100 are not.
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(civil_from_days(11_017), (2000, 3, 1));
        assert_eq!(civil_from_days(-25_509), (1900, 2, 28));
        assert_eq!(civil_from_days(-25_508), (1900, 3, 1));
        assert_eq!(civil_from_days(47_540), (2100, 2, 28));
        assert_eq!(civil_from_days(47_541), (2100, 3, 1));
    }

    #[test]
    fn iso_utc_rounds_millis_and_carries_into_seconds() {
        assert_eq!(iso_utc(0.0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_utc(1_796_083_200.5), "2026-12-01T00:00:00.500Z");
        // 0.9999 s rounds to the next second, not back to .000.
        assert_eq!(iso_utc(1_796_083_200.999_9), "2026-12-01T00:00:01.000Z");
        // Negative epochs still format correctly.
        assert_eq!(iso_utc(-1.5), "1969-12-31T23:59:58.500Z");
    }

    #[test]
    fn date_utc_handles_negative_epochs() {
        assert_eq!(date_utc(0.0), "1970-01-01");
        assert_eq!(date_utc(-1.0), "1969-12-31");
        assert_eq!(date_utc(1_796_169_599.0), "2026-12-01");
        assert_eq!(date_utc(1_796_169_600.0), "2026-12-02");
    }
}
