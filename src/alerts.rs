//! Threshold alert decisions, kept free of UI and clock access.
//!
//! A probe failure fires when it starts; a download below the threshold must
//! persist for [`SPEED_ALERT_STREAK`] consecutive evaluations so a one-second
//! dip cannot trigger it. Each condition is then rate-limited: while it
//! persists, it re-notifies at most once per [`ALERT_MIN_INTERVAL_SEC`].

/// A notification worth showing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Alert {
    /// The latency probe failed (TCP and ICMP).
    ProbeFailed,
    /// Download stayed below the configured threshold; carries the threshold.
    SpeedBelow(f64),
}

/// Minimum seconds between two alerts of the same kind.
pub const ALERT_MIN_INTERVAL_SEC: f64 = 15.0 * 60.0;
/// Consecutive below-threshold evaluations required before the speed alert
/// fires, so a single slow sample cannot trigger it.
pub const SPEED_ALERT_STREAK: u32 = 3;

/// Rate-limits alerts so each condition notifies at most once per interval.
#[derive(Debug)]
pub struct AlertTracker {
    last_probe_alert: f64,
    last_speed_alert: f64,
    below_streak: u32,
}

impl Default for AlertTracker {
    fn default() -> Self {
        // Negative infinity lets the first alert of each kind fire immediately.
        Self {
            last_probe_alert: f64::NEG_INFINITY,
            last_speed_alert: f64::NEG_INFINITY,
            below_streak: 0,
        }
    }
}

impl AlertTracker {
    /// Evaluates the current readings and returns an alert to show, if any.
    ///
    /// `probe_failed` is the latest probe health, `down_mbps` the current
    /// smoothed download rate (or `None` when the sample is stale), and
    /// `speed_threshold` the configured download threshold in Mbps. The
    /// speed alert requires [`SPEED_ALERT_STREAK`] consecutive below-threshold
    /// evaluations. Each condition alerts at most once per
    /// [`ALERT_MIN_INTERVAL_SEC`], so a long outage re-notifies periodically
    /// instead of only at its start.
    pub fn evaluate(
        &mut self,
        now: f64,
        probe_failed: bool,
        down_mbps: Option<f64>,
        speed_threshold: Option<f64>,
    ) -> Option<Alert> {
        if probe_failed && now - self.last_probe_alert >= ALERT_MIN_INTERVAL_SEC {
            self.last_probe_alert = now;
            return Some(Alert::ProbeFailed);
        }
        if let Some(threshold) = speed_threshold {
            let below = down_mbps.is_some_and(|down| down.is_finite() && down < threshold);
            if below {
                self.below_streak = self.below_streak.saturating_add(1);
            } else {
                self.below_streak = 0;
            }
            if below
                && self.below_streak >= SPEED_ALERT_STREAK
                && now - self.last_speed_alert >= ALERT_MIN_INTERVAL_SEC
            {
                self.last_speed_alert = now;
                return Some(Alert::SpeedBelow(threshold));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_failure_alerts_are_rate_limited_and_survive_recovery() {
        let mut tracker = AlertTracker::default();
        assert_eq!(
            tracker.evaluate(1_000.0, true, Some(50.0), None),
            Some(Alert::ProbeFailed)
        );
        // Still failing within the interval: no repeat.
        assert_eq!(tracker.evaluate(1_001.0, true, Some(50.0), None), None);
        // Recovery does not alert.
        assert_eq!(tracker.evaluate(1_002.0, false, Some(50.0), None), None);
        // A new failure within the interval is suppressed...
        assert_eq!(tracker.evaluate(1_003.0, true, Some(50.0), None), None);
        // ...but once the interval has passed, an ongoing failure alerts again.
        assert_eq!(
            tracker.evaluate(1_000.0 + ALERT_MIN_INTERVAL_SEC, true, Some(50.0), None),
            Some(Alert::ProbeFailed)
        );
    }

    #[test]
    fn speed_threshold_alerts_need_a_sustained_streak_and_are_rate_limited() {
        let mut tracker = AlertTracker::default();
        // No threshold configured: never alerts.
        assert_eq!(tracker.evaluate(0.0, false, Some(0.1), None), None);
        // A single below-threshold sample does not fire...
        assert_eq!(tracker.evaluate(100.0, false, Some(5.0), Some(10.0)), None);
        assert_eq!(tracker.evaluate(101.0, false, Some(5.0), Some(10.0)), None);
        // ...but the third consecutive one does.
        assert_eq!(
            tracker.evaluate(102.0, false, Some(5.0), Some(10.0)),
            Some(Alert::SpeedBelow(10.0))
        );
        // Staying below within the interval does not repeat.
        assert_eq!(tracker.evaluate(103.0, false, Some(5.0), Some(10.0)), None);
        // Above the threshold: no alert and the streak resets.
        assert_eq!(tracker.evaluate(104.0, false, Some(12.0), Some(10.0)), None);
        assert_eq!(tracker.evaluate(105.0, false, Some(9.0), Some(10.0)), None);
        assert_eq!(tracker.evaluate(106.0, false, Some(9.0), Some(10.0)), None);
        // Below again for a full streak after the interval: alerts again.
        let late = 100.0 + ALERT_MIN_INTERVAL_SEC;
        assert_eq!(tracker.evaluate(late, false, Some(9.0), Some(10.0)), None);
        assert_eq!(
            tracker.evaluate(late + 1.0, false, Some(9.0), Some(10.0)),
            None
        );
        assert_eq!(
            tracker.evaluate(late + 2.0, false, Some(9.0), Some(10.0)),
            Some(Alert::SpeedBelow(10.0))
        );
    }

    #[test]
    fn stale_samples_never_trigger_the_speed_alert() {
        let mut tracker = AlertTracker::default();
        assert_eq!(tracker.evaluate(0.0, false, Some(1.0), Some(10.0)), None);
        assert_eq!(tracker.evaluate(0.5, false, Some(1.0), Some(10.0)), None);
        assert_eq!(
            tracker.evaluate(1.0, false, Some(1.0), Some(10.0)),
            Some(Alert::SpeedBelow(10.0))
        );
        // A stale sample is not "below the threshold" and resets the streak.
        assert_eq!(tracker.evaluate(2.0, false, None, Some(10.0)), None);
        assert_eq!(tracker.evaluate(3.0, false, None, Some(10.0)), None);
        assert_eq!(
            tracker.evaluate(ALERT_MIN_INTERVAL_SEC, false, None, Some(10.0)),
            None
        );
    }

    #[test]
    fn probe_and_speed_alerts_are_independent() {
        let mut tracker = AlertTracker::default();
        // Both conditions at once: the probe alert wins this round.
        assert_eq!(
            tracker.evaluate(0.0, true, Some(1.0), Some(10.0)),
            Some(Alert::ProbeFailed)
        );
        // The speed alert fires on a later evaluation once it has built up
        // its own streak; use a fresh tracker to keep the intervals independent.
        let mut other = AlertTracker::default();
        assert_eq!(other.evaluate(0.0, false, Some(1.0), Some(10.0)), None);
        assert_eq!(other.evaluate(1.0, false, Some(1.0), Some(10.0)), None);
        assert_eq!(
            other.evaluate(2.0, false, Some(1.0), Some(10.0)),
            Some(Alert::SpeedBelow(10.0))
        );
    }
}
