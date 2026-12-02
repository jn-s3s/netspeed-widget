//! Persistent traffic history: per-day byte totals and a speedtest log.
//!
//! The history lives in `history.json` beside the config, written through a
//! staging file that is renamed into place, so a crash never leaves a torn
//! file. Day buckets remember the session counters at their last record, so
//! an app restart mid-day still attributes traffic correctly: after a restart
//! the session counter is smaller than the stored one and the whole new
//! session is counted once.
//!
//! Records are saved at most once a minute while traffic arrives; [`flush`]
//! forces a save on shutdown and before an export.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::clock::{date_utc, iso_utc, now_epoch};
use crate::config::{HISTORY_DAYS_KEPT, HISTORY_SPEEDTESTS_KEPT};
use crate::format::transfer_label;
use crate::logger;
use crate::paths::config_path;

/// Name of the history file inside the app data directory.
pub const HISTORY_FILE: &str = "history.json";
/// How many records trigger a background save.
const SAVE_EVERY_RECORDS: u32 = 60;

/// One calendar day of traffic. Session counters are internal bookkeeping.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DayTotal {
    pub date: String,
    pub down_bytes: u64,
    pub up_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_down_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_up_bytes: Option<u64>,
}

/// One saved speedtest measurement.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HistorySpeedtest {
    pub down_mbps: f64,
    pub up_mbps: f64,
    pub ts: f64,
    #[serde(default)]
    pub source: String,
}

/// The persisted history.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct History {
    #[serde(default)]
    days: Vec<DayTotal>,
    #[serde(default)]
    speedtests: Vec<HistorySpeedtest>,
}

impl History {
    /// Folds the current session byte counters into today's bucket.
    pub fn record_session_bytes(&mut self, down_bytes: u64, up_bytes: u64, now: f64) {
        let date = date_utc(now);
        // Keep days sorted by date (YYYY-MM-DD sorts lexicographically) so the
        // retention cap below always evicts the oldest day, even if the system
        // clock jumps backwards between records.
        let index = match self.days.iter().position(|day| day.date == date) {
            Some(index) => index,
            None => {
                let insert_at = self
                    .days
                    .iter()
                    .position(|day| day.date.as_str() > date.as_str())
                    .unwrap_or(self.days.len());
                self.days.insert(
                    insert_at,
                    DayTotal {
                        date,
                        ..DayTotal::default()
                    },
                );
                insert_at
            }
        };
        let day = &mut self.days[index];
        // A counter below the stored session value means the app restarted
        // (or the counter reset): count the whole current session once.
        let down_delta = match day.session_down_bytes {
            Some(previous) if down_bytes >= previous => down_bytes - previous,
            _ => down_bytes,
        };
        let up_delta = match day.session_up_bytes {
            Some(previous) if up_bytes >= previous => up_bytes - previous,
            _ => up_bytes,
        };
        day.down_bytes = day.down_bytes.saturating_add(down_delta);
        day.up_bytes = day.up_bytes.saturating_add(up_delta);
        day.session_down_bytes = Some(down_bytes);
        day.session_up_bytes = Some(up_bytes);
        while self.days.len() > HISTORY_DAYS_KEPT {
            self.days.remove(0);
        }
    }

    /// Appends a speedtest result to the log, keeping it bounded.
    pub fn record_speedtest(&mut self, down_mbps: f64, up_mbps: f64, source: &str) {
        self.speedtests.push(HistorySpeedtest {
            down_mbps,
            up_mbps,
            ts: now_epoch(),
            source: source.to_string(),
        });
        while self.speedtests.len() > HISTORY_SPEEDTESTS_KEPT {
            self.speedtests.remove(0);
        }
    }

    /// The total bytes transferred on the UTC date of `now`, if recorded.
    pub fn day_total(&self, now: f64) -> Option<(u64, u64)> {
        let date = date_utc(now);
        self.days
            .iter()
            .find(|day| day.date == date)
            .map(|day| (day.down_bytes, day.up_bytes))
    }

    /// The total bytes transferred over the last `days` UTC days including today.
    pub fn recent_total(&self, days: u32, now: f64) -> (u64, u64) {
        let today = (now.floor() as i64).div_euclid(86_400);
        let cutoff = today - i64::from(days) + 1;
        self.days
            .iter()
            .filter(|day| day_number_of(&day.date).is_some_and(|n| n >= cutoff))
            .fold((0_u64, 0_u64), |(down, up), day| {
                (
                    down.saturating_add(day.down_bytes),
                    up.saturating_add(day.up_bytes),
                )
            })
    }

    /// One-line summary for the details panel and tooltip.
    pub fn summary(&self, now: f64) -> String {
        let mb = |bytes: u64| transfer_label(bytes as f64 / 1_000_000.0);
        let today = self.day_total(now).unwrap_or((0, 0));
        let week = self.recent_total(7, now);
        let yesterday = {
            let date = date_utc(now - 86_400.0);
            self.days
                .iter()
                .find(|day| day.date == date)
                .map(|day| (day.down_bytes, day.up_bytes))
                .unwrap_or((0, 0))
        };
        format!(
            "History: today ↓ {} / ↑ {} · yesterday ↓ {} / ↑ {} · last 7 days ↓ {} / ↑ {} · {} saved speedtests",
            mb(today.0),
            mb(today.1),
            mb(yesterday.0),
            mb(yesterday.1),
            mb(week.0),
            mb(week.1),
            self.speedtests.len()
        )
    }

    /// Renders the whole history as CSV: daily totals, then speedtests.
    pub fn to_csv(&self) -> String {
        let mut out = String::from("date,down_bytes,up_bytes,down_mb,up_mb\n");
        for day in &self.days {
            out.push_str(&format!(
                "{},{},{},{:.3},{:.3}\n",
                csv_field(&day.date),
                day.down_bytes,
                day.up_bytes,
                day.down_bytes as f64 / 1e6,
                day.up_bytes as f64 / 1e6,
            ));
        }
        out.push_str("\ntimestamp,down_mbps,up_mbps,source\n");
        for test in &self.speedtests {
            out.push_str(&format!(
                "{},{:.2},{:.2},{}\n",
                csv_field(&iso_utc(test.ts)),
                test.down_mbps,
                test.up_mbps,
                csv_field(&test.source),
            ));
        }
        out
    }
}

/// Days since the Unix epoch for a `YYYY-MM-DD` date, if parseable.
fn day_number_of(date: &str) -> Option<i64> {
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (y, m) = if month <= 2 {
        (year - 1, month + 12)
    } else {
        (year, month)
    };
    let days = 365 * y + y / 4 - y / 100 + y / 400 + (153 * (m - 3) + 2) / 5 + day - 1;
    Some(days - 719_468)
}

/// Quotes a CSV field when it contains a separator, quote or newline.
fn csv_field(value: &str) -> String {
    if value
        .bytes()
        .any(|b| matches!(b, b',' | b'"' | b'\n' | b'\r'))
    {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

/// Loads the history from `path`, using an empty history for missing or
/// unreadable files.
fn load(path: &Path) -> History {
    let Ok(text) = fs::read_to_string(path) else {
        return History::default();
    };
    match serde_json::from_str::<History>(&text) {
        Ok(history) => history,
        Err(err) => {
            logger::warning(
                "history",
                &format!(
                    "invalid history at {}: {err}; starting empty",
                    path.display()
                ),
            );
            History::default()
        }
    }
}

/// Writes the history in one step, leaving the old file intact on failure.
fn save(history: &History, path: &Path) {
    let staging = path.with_extension("json.tmp");
    let text = match serde_json::to_string_pretty(history) {
        Ok(text) => text,
        Err(err) => {
            logger::error(
                "history",
                &format!("could not serialise the history: {err}"),
            );
            return;
        }
    };
    if let Err(err) = fs::write(&staging, text) {
        logger::error(
            "history",
            &format!("failed to save history via {}: {err}", staging.display()),
        );
        let _ = fs::remove_file(&staging);
        return;
    }
    if let Err(err) = fs::rename(&staging, path) {
        logger::error(
            "history",
            &format!("failed to replace history at {}: {err}", path.display()),
        );
        let _ = fs::remove_file(&staging);
    }
}

/// The shared history, loaded on first use.
static STORE: OnceLock<Mutex<(History, u32, PathBuf)>> = OnceLock::new();

fn store() -> &'static Mutex<(History, u32, PathBuf)> {
    STORE.get_or_init(|| {
        let path = config_path(HISTORY_FILE);
        let history = load(&path);
        Mutex::new((history, 0, path))
    })
}

fn record(apply: impl FnOnce(&mut History)) {
    let mut guard = store().lock().unwrap_or_else(|err| err.into_inner());
    let (history, pending, path) = &mut *guard;
    apply(history);
    *pending += 1;
    if *pending >= SAVE_EVERY_RECORDS {
        *pending = 0;
        save(history, path);
    }
}

/// Records the current session byte counters, saving periodically.
pub fn record_session_bytes(down_bytes: u64, up_bytes: u64) {
    let now = now_epoch();
    record(|history| history.record_session_bytes(down_bytes, up_bytes, now));
}

/// Records a measured speedtest in the persistent log.
pub fn record_speedtest(down_mbps: f64, up_mbps: f64, source: &str) {
    record(|history| history.record_speedtest(down_mbps, up_mbps, source));
}

/// The one-line history summary for the details panel.
pub fn summary() -> String {
    let guard = store().lock().unwrap_or_else(|err| err.into_inner());
    guard.0.summary(now_epoch())
}

/// Writes the full history as CSV to `path`.
///
/// # Errors
/// Returns the I/O error when the file cannot be written.
pub fn export_csv(path: &Path) -> Result<(), String> {
    let mut guard = store().lock().unwrap_or_else(|err| err.into_inner());
    let (history, _, _) = &mut *guard;
    let csv = history.to_csv();
    fs::write(path, csv).map_err(|err| format!("could not write {}: {err}", path.display()))
}

/// Saves any unsaved records; called on shutdown and before exports.
pub fn flush() {
    let mut guard = store().lock().unwrap_or_else(|err| err.into_inner());
    let (history, pending, path) = &mut *guard;
    if *pending > 0 {
        *pending = 0;
        save(history, path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn history_with_days() -> History {
        let mut history = History::default();
        history.record_session_bytes(1_000_000, 500_000, 1_796_083_200.0); // 2026-12-01
        history.record_session_bytes(3_000_000, 1_500_000, 1_796_083_200.0 + 60.0);
        history
    }

    #[test]
    fn session_bytes_accumulate_per_day_and_survive_a_restart() {
        let mut history = history_with_days();
        // Same day, counters grew: only the delta is added.
        history.record_session_bytes(4_000_000, 2_000_000, 1_796_083_200.0 + 120.0);
        let (down, up) = history.day_total(1_796_083_200.0).unwrap();
        assert_eq!((down, up), (4_000_000, 2_000_000));
        // After an app restart the session counter is small again: the whole
        // new session counts once, without doubling the earlier traffic.
        history.record_session_bytes(500_000, 100_000, 1_796_083_200.0 + 180.0);
        let (down, up) = history.day_total(1_796_083_200.0).unwrap();
        assert_eq!((down, up), (4_500_000, 2_100_000));
    }

    #[test]
    fn days_roll_over_and_are_capped() {
        let mut history = History::default();
        for day in 0..(HISTORY_DAYS_KEPT as i64 + 5) {
            let now = 1_796_083_200.0 + day as f64 * 86_400.0;
            history.record_session_bytes(1_000_000, 0, now);
        }
        assert_eq!(history.days.len(), HISTORY_DAYS_KEPT);
        // The oldest kept day is the most recent HISTORY_DAYS_KEPT days.
        let first = date_utc(1_796_083_200.0 + 5.0 * 86_400.0);
        assert_eq!(history.days.first().unwrap().date, first);
        assert_eq!(history.days.len(), HISTORY_DAYS_KEPT);
    }

    #[test]
    fn a_backwards_clock_jump_keeps_days_sorted_and_evicts_the_oldest() {
        let mut history = History::default();
        let base = 1_796_083_200.0; // 2026-12-01
                                    // Fill to the cap, then jump the clock back a day.
        for day in 0..HISTORY_DAYS_KEPT as i64 {
            history.record_session_bytes(1_000, 0, base + day as f64 * 86_400.0);
        }
        history.record_session_bytes(1_000, 0, base - 86_400.0); // clock jumped back
        assert_eq!(history.days.len(), HISTORY_DAYS_KEPT);
        // Days stay sorted and the evicted day is the oldest one (2026-12-01),
        // not the newly appended older-dated entry.
        assert!(history
            .days
            .windows(2)
            .all(|w| w[0].date.as_str() < w[1].date.as_str()));
        assert_eq!(history.days.first().unwrap().date, date_utc(base));
        assert_eq!(
            history.days.last().unwrap().date,
            date_utc(base + 89.0 * 86_400.0)
        );
    }

    #[test]
    fn speedtests_are_logged_and_capped() {
        let mut history = History::default();
        for index in 0..(HISTORY_SPEEDTESTS_KEPT + 10) {
            history.record_speedtest(index as f64, 1.0, "http-transfer");
        }
        assert_eq!(history.speedtests.len(), HISTORY_SPEEDTESTS_KEPT);
        assert_eq!(history.speedtests[0].down_mbps, 10.0);
        assert_eq!(history.speedtests.last().unwrap().source, "http-transfer");
    }

    #[test]
    fn recent_total_spans_the_requested_number_of_days() {
        let mut history = History::default();
        let base = 1_796_083_200.0; // 2026-12-01T00:00:00Z
        for day in 0..10 {
            history.record_session_bytes(
                (day + 1) as u64 * 1_000_000,
                0,
                base + day as f64 * 86_400.0,
            );
        }
        let (down, _) = history.recent_total(7, base + 9.0 * 86_400.0);
        // Days 3..=9 (7 days ending today): 4+5+6+7+8+9+10 = 49 MB.
        assert_eq!(down, 49_000_000);
        let (down_all, _) = history.recent_total(30, base + 9.0 * 86_400.0);
        assert_eq!(down_all, 55_000_000);
    }

    #[test]
    fn summary_mentions_today_week_and_speedtest_count() {
        let mut history = history_with_days();
        history.record_speedtest(100.0, 20.0, "http-transfer");
        let summary = history.summary(1_796_083_200.0 + 60.0);
        assert!(summary.contains("today ↓ 3.0 MB"), "{summary}");
        assert!(summary.contains("last 7 days"), "{summary}");
        assert!(summary.contains("1 saved speedtests"), "{summary}");
    }

    #[test]
    fn csv_has_both_sections_and_escapes_fields() {
        let mut history = history_with_days();
        history.record_speedtest(100.0, 20.0, "http, \"quoted\"");
        let csv = history.to_csv();
        let mut sections = csv.split("\n\n");
        let days = sections.next().unwrap();
        assert!(days.starts_with("date,down_bytes,up_bytes,down_mb,up_mb\n"));
        assert!(days.contains("2026-12-01,3000000,1500000,3.000,1.500"));
        let tests = sections.next().unwrap();
        assert!(tests.starts_with("timestamp,down_mbps,up_mbps,source\n"));
        assert!(tests.contains("\"http, \"\"quoted\"\"\""));
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
    }

    #[test]
    fn save_and_load_round_trip_through_a_staging_file() {
        let directory =
            std::env::temp_dir().join(format!("netspeed-history-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(HISTORY_FILE);
        let mut history = history_with_days();
        history.record_speedtest(42.0, 7.0, "http-transfer");
        save(&history, &path);
        assert!(!path.with_extension("json.tmp").exists());
        let restored = load(&path);
        assert_eq!(restored.days.len(), 1);
        assert_eq!(
            restored.day_total(1_796_083_200.0),
            Some((3_000_000, 1_500_000))
        );
        assert_eq!(restored.speedtests.len(), 1);
        assert_eq!(restored.speedtests[0].down_mbps, 42.0);

        // A corrupt file loads as an empty history instead of failing.
        fs::write(&path, "{not json").unwrap();
        assert_eq!(load(&path).days.len(), 0);

        fs::remove_file(&path).unwrap();
        fs::remove_dir(&directory).unwrap();
    }

    #[test]
    fn day_number_of_matches_the_civil_calendar() {
        assert_eq!(day_number_of("1970-01-01"), Some(0));
        assert_eq!(day_number_of("2026-12-01"), Some(20_788));
        assert_eq!(day_number_of("2024-02-29"), Some(19_782)); // leap day
        assert_eq!(day_number_of("2026-13-01"), None);
        assert_eq!(day_number_of("2026-12-32"), None);
        assert_eq!(day_number_of("not-a-date"), None);
        assert_eq!(day_number_of("2026-12-01x"), None);
    }
}
