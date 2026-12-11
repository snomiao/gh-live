//! Time: RFC3339, elapsed, `fuzzy_ago` and the clocks.
//!
//! Lane F. RFC3339 parse and format (about 60 lines, no chrono, civil-from-days), `elapsed(secs)` as
//! `1s`/`18m23s`/`1h2m3s`, `fuzzy_ago` ported from gh `text.FuzzyAgo`, `SystemClock`, `FixedClock` (`GH_LIVE_NOW`).
//! The clocks are done; the formatting functions are stubs with documented defaults.

use crate::compat::types::Clock;

/// The real wall clock.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }
}

/// A clock that always says the same time (parity runs and tests).
pub struct FixedClock(pub i64);

impl Clock for FixedClock {
    fn now_ms(&self) -> i64 { self.0 }
}

/// `GH_LIVE_NOW` as a clock when set, else the system clock. The skeleton reads whole epoch seconds;
/// lane F decides whether to accept RFC3339 as well.
pub fn clock_from_env() -> Box<dyn Clock> {
    match std::env::var("GH_LIVE_NOW").ok().and_then(|v| v.trim().parse::<i64>().ok()) {
        Some(secs) => Box::new(FixedClock(secs * 1000)),
        None => Box::new(SystemClock),
    }
}

/// `2024-05-01T12:34:56Z` to seconds since the epoch. Skeleton stub: None.
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let _ = s;
    None
}

/// Seconds since the epoch to `2024-05-01T12:34:56Z`. Skeleton stub: the empty string.
pub fn format_rfc3339(secs: i64) -> String {
    let _ = secs;
    String::new()
}

/// Run elapsed time: `1s`, `18m23s`, `1h2m3s`; negative is `0s`. Skeleton stub: the empty string.
pub fn elapsed(secs: i64) -> String {
    let _ = secs;
    String::new()
}

/// gh's `text.FuzzyAgo(now, then)` ("about 2 hours ago"). Skeleton stub: the empty string.
pub fn fuzzy_ago(now_secs: i64, then_secs: i64) -> String {
    let _ = (now_secs, then_secs);
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clocks() {
        assert_eq!(FixedClock(42).now_ms(), 42);
        assert!(SystemClock.now_ms() > 1_700_000_000_000);
    }
}
