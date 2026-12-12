//! Time: RFC3339, elapsed, `fuzzy_ago` and the clocks.
//!
//! Lane F. No chrono: RFC3339 is parsed and formatted with Howard Hinnant's `days_from_civil` /
//! `civil_from_days`. `elapsed` prints a whole-second `time.Duration` the way Go does (`1s`, `18m23s`, `1h2m3s`,
//! and `1m0s` / `1h0m0s` for exact units). `fuzzy_ago` is `text.RelativeTimeAgo` from cli/go-gh (the function
//! behind gh's `text.FuzzyAgo`), see the attribution on it.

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

/// A clock that always says the same time (parity runs and tests). The value is epoch milliseconds.
pub struct FixedClock(pub i64);

impl Clock for FixedClock {
    fn now_ms(&self) -> i64 { self.0 }
}

/// `GH_LIVE_NOW` as a clock when set (whole epoch seconds, or an RFC3339 timestamp), else the system clock.
pub fn clock_from_env() -> Box<dyn Clock> {
    match std::env::var("GH_LIVE_NOW").ok().as_deref().and_then(parse_now) {
        Some(secs) => Box::new(FixedClock(secs * 1000)),
        None => Box::new(SystemClock),
    }
}

/// The value of `GH_LIVE_NOW`: epoch seconds (`1796999840`) or RFC3339 (`2026-12-11T14:37:20Z`).
pub fn parse_now(v: &str) -> Option<i64> {
    let v = v.trim();
    v.parse::<i64>().ok().or_else(|| parse_rfc3339(v))
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Hinnant's `days_from_civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400; // [0, 399]
    let mp = (m + 9) % 12; // March = 0
    let doy = (153 * mp + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

/// The date of a day count since 1970-01-01 (Hinnant's `civil_from_days`): (year, month 1-12, day 1-31).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d)
}

fn is_leap(y: i64) -> bool { (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 }

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => if is_leap(y) { 29 } else { 28 },
    }
}

/// `n` ASCII digits at `b[at..]` as a number.
fn digits(b: &[u8], at: usize, n: usize) -> Option<i64> {
    let s = b.get(at..at + n)?;
    if !s.iter().all(u8::is_ascii_digit) { return None; }
    Some(s.iter().fold(0i64, |a, c| a * 10 + (c - b'0') as i64))
}

/// `2024-05-01T12:34:56Z` to seconds since the epoch (negative before 1970).
///
/// Accepts what Go's `time.Parse(time.RFC3339, ...)` accepts: `T` and `Z` upper case, an optional fraction of a
/// second (dropped) and a numeric `+hh:mm` / `-hh:mm` offset. Anything else, an impossible date (`2023-02-29`,
/// month 13), hour 24 or second 60 is `None`.
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let (y, mo, d) = (digits(b, 0, 4)?, digits(b, 5, 2)?, digits(b, 8, 2)?);
    let (h, mi, sec) = (digits(b, 11, 2)?, digits(b, 14, 2)?, digits(b, 17, 2)?);
    if !(1..=12).contains(&mo) || d < 1 || d > days_in_month(y, mo) || h > 23 || mi > 59 || sec > 59 {
        return None;
    }
    let mut i = 19;
    if b.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) { i += 1; }
        if i == start { return None; }
    }
    let offset = match b.get(i)? {
        b'Z' if i + 1 == b.len() => 0,
        sign @ (b'+' | b'-') if i + 6 == b.len() && b[i + 3] == b':' => {
            let (oh, om) = (digits(b, i + 1, 2)?, digits(b, i + 4, 2)?);
            if oh > 23 || om > 59 { return None; }
            let secs = oh * 3600 + om * 60;
            if *sign == b'+' { secs } else { -secs }
        }
        _ => return None,
    };
    Some(days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + sec - offset)
}

/// Seconds since the epoch to `2024-05-01T12:34:56Z` (UTC, like gh's `t.Format(time.RFC3339)` on the API's `Z`
/// times). The year is at least four digits.
pub fn format_rfc3339(secs: i64) -> String {
    let (y, mo, d) = civil_from_days(secs.div_euclid(86_400));
    let rem = secs.rem_euclid(86_400);
    format!("{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// A whole-second duration as Go's `time.Duration.String` prints it: `0s`, `1s`, `18m23s`, `1m0s`, `1h2m3s`,
/// `1h0m0s` (never days: `25h0m0s`). Negative is `0s`, because gh clamps a negative run duration to zero.
pub fn elapsed(secs: i64) -> String {
    let s = secs.max(0);
    let (h, m, sec) = (s / 3600, s % 3600 / 60, s % 60);
    if h > 0 {
        format!("{h}h{m}m{sec}s")
    } else if m > 0 {
        format!("{m}m{sec}s")
    } else {
        format!("{sec}s")
    }
}

/// Like [`elapsed`] for a duration in milliseconds, rounded to the nearest second with halves rounding up, as
/// gh does for a run that is still going (`d.Round(time.Second)`).
pub fn elapsed_ms(ms: i64) -> String {
    elapsed(if ms <= 0 { 0 } else { (ms + 500) / 1000 })
}

fn pluralize(n: i64, unit: &str) -> String {
    if n == 1 { format!("{n} {unit}") } else { format!("{n} {unit}s") }
}

/// gh's `text.FuzzyAgo(now, then)`: "less than a minute ago", "about 2 hours ago", "about 3 months ago".
///
/// Ported from `RelativeTimeAgo` in github.com/cli/go-gh/v2/pkg/text (v2.16.1, the version gh 2.102.0 builds
/// with; MIT, Copyright (c) 2021 GitHub Inc.), which `internal/text.FuzzyAgo` in cli/cli calls. Same thresholds
/// and the same truncating integer division: a month is 30 days, a year is 365 days, and a time in the future
/// is "less than a minute ago".
pub fn fuzzy_ago(now_secs: i64, then_secs: i64) -> String {
    let ago = now_secs - then_secs;
    let about = |n: i64, unit: &str| format!("about {} ago", pluralize(n, unit));
    if ago < 60 {
        "less than a minute ago".to_string()
    } else if ago < 3600 {
        about(ago / 60, "minute")
    } else if ago < 86_400 {
        about(ago / 3600, "hour")
    } else if ago < 30 * 86_400 {
        about(ago / 86_400, "day")
    } else if ago < 365 * 86_400 {
        about(ago / 86_400 / 30, "month")
    } else {
        about(ago / (365 * 86_400), "year")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FUZZY_GOLDEN: &str = include_str!("../../tests/fixtures/render/fuzzy.tsv");
    const ELAPSED_GOLDEN: &str = include_str!("../../tests/fixtures/render/elapsed.tsv");

    fn data_lines(s: &str) -> impl Iterator<Item = Vec<&str>> {
        s.lines().filter(|l| !l.starts_with('#') && !l.is_empty()).map(|l| l.split('\t').collect())
    }

    #[test]
    fn clocks() {
        assert_eq!(FixedClock(42).now_ms(), 42);
        assert!(SystemClock.now_ms() > 1_700_000_000_000);
    }

    #[test]
    fn gh_live_now_accepts_epoch_seconds_and_rfc3339() {
        assert_eq!(parse_now("1796999840"), Some(1_796_999_840));
        assert_eq!(parse_now(" 1796999840\n"), Some(1_796_999_840));
        assert_eq!(parse_now("2026-12-11T14:37:20Z"), Some(1_796_999_840));
        assert_eq!(parse_now("tomorrow"), None);
        assert_eq!(parse_now(""), None);
    }

    #[test]
    fn rfc3339_known_instants() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339("1969-12-31T23:59:59Z"), Some(-1));
        assert_eq!(parse_rfc3339("2000-01-01T00:00:00Z"), Some(946_684_800));
        assert_eq!(parse_rfc3339("2024-05-01T12:34:56Z"), Some(1_714_566_896));
        assert_eq!(parse_rfc3339("2026-12-11T14:37:20Z"), Some(1_796_999_840));
        // gh prints this for a job that has not started (Go's zero time)
        assert_eq!(parse_rfc3339("0001-01-01T00:00:00Z"), Some(-62_135_596_800));
        assert_eq!(parse_rfc3339("9999-12-31T23:59:59Z"), Some(253_402_300_799));
    }

    #[test]
    fn rfc3339_leap_years() {
        // 2024 is a leap year, 1900 and 2100 are not, 2000 is.
        assert_eq!(parse_rfc3339("2024-02-29T00:00:00Z"), Some(1_709_164_800));
        assert_eq!(parse_rfc3339("2024-03-01T00:00:00Z"), Some(1_709_164_800 + 86_400));
        assert_eq!(parse_rfc3339("2023-02-29T00:00:00Z"), None);
        assert_eq!(parse_rfc3339("1900-02-29T00:00:00Z"), None);
        assert_eq!(parse_rfc3339("2100-02-29T00:00:00Z"), None);
        assert!(parse_rfc3339("2000-02-29T00:00:00Z").is_some());
        assert_eq!(parse_rfc3339("2000-03-01T00:00:00Z").unwrap() - parse_rfc3339("2000-02-29T00:00:00Z").unwrap(), 86_400);
        assert_eq!(parse_rfc3339("1900-03-01T00:00:00Z").unwrap() - parse_rfc3339("1900-02-28T00:00:00Z").unwrap(), 86_400);
        assert_eq!(format_rfc3339(1_709_164_800), "2024-02-29T00:00:00Z");
        assert_eq!(format_rfc3339(1_709_164_800 + 86_399), "2024-02-29T23:59:59Z");
        assert_eq!(format_rfc3339(1_709_164_800 + 86_400), "2024-03-01T00:00:00Z");
        assert_eq!(format_rfc3339(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(format_rfc3339(4_107_542_400), "2100-03-01T00:00:00Z");
    }

    #[test]
    fn rfc3339_month_ends() {
        let lens = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
        for (i, len) in lens.iter().enumerate() {
            let m = i + 1;
            let last = format!("2023-{m:02}-{len:02}T23:59:59Z");
            let over = format!("2023-{m:02}-{:02}T00:00:00Z", len + 1);
            assert!(parse_rfc3339(&last).is_some(), "{last}");
            assert_eq!(parse_rfc3339(&over), None, "{over}");
            // the last second of the month is followed by the first of the next one
            let t = parse_rfc3339(&last).unwrap() + 1;
            let next = if m == 12 { "2024-01-01T00:00:00Z".to_string() } else { format!("2023-{:02}-01T00:00:00Z", m + 1) };
            assert_eq!(format_rfc3339(t), next);
        }
        assert_eq!(parse_rfc3339("2024-02-30T00:00:00Z"), None);
        assert_eq!(parse_rfc3339("2024-04-31T00:00:00Z"), None);
        assert_eq!(parse_rfc3339("2024-13-01T00:00:00Z"), None);
        assert_eq!(parse_rfc3339("2024-00-10T00:00:00Z"), None);
        assert_eq!(parse_rfc3339("2024-01-00T00:00:00Z"), None);
    }

    #[test]
    fn rfc3339_rejects_malformed_input() {
        for bad in [
            "", "2024-05-01", "2024-05-01T12:34:56", "2024-05-01 12:34:56Z", "2024-05-01T12:34:56z", "2024-05-01t12:34:56Z",
            "2024-05-01T24:00:00Z", "2024-05-01T12:60:00Z", "2024-05-01T12:34:60Z", "2024-05-01T12:34:56ZZ",
            "2024-05-01T12:34:56.Z", "2024-05-01T12:34:56+0100", "2024-05-01T12:34:56+24:00", "20240501T123456Z",
            "2024-05-01T12:34:5xZ", "-024-05-01T12:34:56Z", "2024-05-01T12:34:56Z\n",
        ] {
            assert_eq!(parse_rfc3339(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn rfc3339_fraction_and_offsets() {
        assert_eq!(parse_rfc3339("2024-05-01T12:34:56.789Z"), Some(1_714_566_896));
        assert_eq!(parse_rfc3339("2024-05-01T12:34:56+00:00"), Some(1_714_566_896));
        assert_eq!(parse_rfc3339("2024-05-01T14:34:56+02:00"), Some(1_714_566_896));
        assert_eq!(parse_rfc3339("2024-05-01T07:04:56-05:30"), Some(1_714_566_896));
        // an offset can cross a date line, a month end and a year end
        assert_eq!(parse_rfc3339("2024-01-01T00:30:00+01:00"), parse_rfc3339("2023-12-31T23:30:00Z"));
    }

    #[test]
    fn rfc3339_round_trips_across_the_calendar() {
        // every day from 1900 to 2110 (all leap rules), then year 0001 to 9999 in coarse steps
        let days = (-25_567i64..50_000).chain((-719_162..2_932_897).step_by(997));
        for day in days {
            for t in [0i64, 1, 43_200, 86_399] {
                let secs = day * 86_400 + t;
                let s = format_rfc3339(secs);
                assert_eq!(parse_rfc3339(&s), Some(secs), "{s}");
            }
        }
    }

    #[test]
    fn civil_conversion_matches_a_reference_for_each_year_start() {
        // 1 January of years with known epoch days (checked against `date -u -d`)
        for (y, days) in [(1970, 0), (1971, 365), (1972, 730), (1973, 1096), (2000, 10_957), (2001, 11_323), (2038, 24_837)] {
            assert_eq!(days_from_civil(y, 1, 1), days, "{y}");
            assert_eq!(civil_from_days(days), (y, 1, 1), "{y}");
        }
    }

    #[test]
    fn elapsed_formats_like_go_durations() {
        assert_eq!(elapsed(0), "0s");
        assert_eq!(elapsed(1), "1s");
        assert_eq!(elapsed(59), "59s");
        assert_eq!(elapsed(60), "1m0s");
        assert_eq!(elapsed(61), "1m1s");
        assert_eq!(elapsed(18 * 60 + 23), "18m23s");
        assert_eq!(elapsed(3599), "59m59s");
        assert_eq!(elapsed(3600), "1h0m0s");
        assert_eq!(elapsed(3600 + 2 * 60 + 3), "1h2m3s");
        assert_eq!(elapsed(25 * 3600), "25h0m0s");
        assert_eq!(elapsed(-1), "0s");
        assert_eq!(elapsed(-86_400), "0s");
    }

    #[test]
    fn elapsed_ms_rounds_to_the_nearest_second() {
        assert_eq!(elapsed_ms(-5), "0s");
        assert_eq!(elapsed_ms(0), "0s");
        assert_eq!(elapsed_ms(499), "0s");
        assert_eq!(elapsed_ms(500), "1s");
        assert_eq!(elapsed_ms(1499), "1s");
        assert_eq!(elapsed_ms(1500), "2s");
        assert_eq!(elapsed_ms(18 * 60_000 + 23_400), "18m23s");
    }

    #[test]
    fn elapsed_matches_gh_run_list() {
        let mut checked = 0;
        for c in data_lines(ELAPSED_GOLDEN) {
            let (started, updated, want) = (parse_rfc3339(c[0]).unwrap(), parse_rfc3339(c[2]).unwrap(), c[3]);
            assert_eq!(elapsed(updated - started), want, "{}", c[4]);
            checked += 1;
        }
        assert!(checked >= 20);
        // the captured set covers every shape gh printed
        let all: Vec<_> = data_lines(ELAPSED_GOLDEN).map(|c| c[3].to_string()).collect();
        assert!(all.iter().any(|e| e == "0s") && all.iter().any(|e| e == "1m0s"));
        assert!(all.iter().any(|e| e.contains('h')) && all.iter().any(|e| e.contains('m') && !e.contains('h')));
    }

    #[test]
    fn fuzzy_ago_matches_go_gh_unit_table() {
        // The table in go-gh's pkg/text/text_test.go (TestRelativeTimeAgo), with now = 2020-11-22 14:00:00.
        let now = parse_rfc3339("2020-11-22T14:00:00Z").unwrap();
        for (then, want) in [
            ("2020-11-22T14:00:00Z", "less than a minute ago"),
            ("2020-11-22T13:59:30Z", "less than a minute ago"),
            ("2020-11-22T13:59:00Z", "about 1 minute ago"),
            ("2020-11-22T13:30:00Z", "about 30 minutes ago"),
            ("2020-11-22T13:00:00Z", "about 1 hour ago"),
            ("2020-11-22T02:00:00Z", "about 12 hours ago"),
            ("2020-11-21T14:00:00Z", "about 1 day ago"),
            ("2020-11-07T14:00:00Z", "about 15 days ago"),
            ("2020-10-24T14:00:00Z", "about 29 days ago"),
            ("2020-10-23T14:00:00Z", "about 1 month ago"),
            ("2020-09-23T14:00:00Z", "about 2 months ago"),
            ("2019-11-22T14:00:00Z", "about 1 year ago"),
            ("2018-11-22T14:00:00Z", "about 2 years ago"),
        ] {
            assert_eq!(fuzzy_ago(now, parse_rfc3339(then).unwrap()), want, "{then}");
        }
    }

    #[test]
    fn fuzzy_ago_boundaries() {
        let n = 10_000_000_000;
        assert_eq!(fuzzy_ago(n, n + 100), "less than a minute ago"); // the future
        assert_eq!(fuzzy_ago(n, n - 59), "less than a minute ago");
        assert_eq!(fuzzy_ago(n, n - 60), "about 1 minute ago");
        assert_eq!(fuzzy_ago(n, n - 119), "about 1 minute ago");
        assert_eq!(fuzzy_ago(n, n - 120), "about 2 minutes ago");
        assert_eq!(fuzzy_ago(n, n - 3599), "about 59 minutes ago");
        assert_eq!(fuzzy_ago(n, n - 3600), "about 1 hour ago");
        assert_eq!(fuzzy_ago(n, n - 86_399), "about 23 hours ago");
        assert_eq!(fuzzy_ago(n, n - 86_400), "about 1 day ago");
        assert_eq!(fuzzy_ago(n, n - 30 * 86_400 + 1), "about 29 days ago");
        assert_eq!(fuzzy_ago(n, n - 30 * 86_400), "about 1 month ago");
        assert_eq!(fuzzy_ago(n, n - 59 * 86_400), "about 1 month ago");
        assert_eq!(fuzzy_ago(n, n - 60 * 86_400), "about 2 months ago");
        assert_eq!(fuzzy_ago(n, n - 364 * 86_400), "about 12 months ago");
        assert_eq!(fuzzy_ago(n, n - 365 * 86_400), "about 1 year ago");
        assert_eq!(fuzzy_ago(n, n - 729 * 86_400), "about 1 year ago");
        assert_eq!(fuzzy_ago(n, n - 730 * 86_400), "about 2 years ago");
    }

    #[test]
    fn fuzzy_ago_matches_gh_run_view() {
        let mut checked = 0;
        for c in data_lines(FUZZY_GOLDEN) {
            let (now, started) = (c[0].parse::<i64>().unwrap(), parse_rfc3339(c[1]).unwrap());
            let want = c[2].split_once("Triggered via ").unwrap().1;
            let want = want.split_once(' ').unwrap().1; // drop the event name
            assert_eq!(fuzzy_ago(now, started), want, "{}", c[2]);
            checked += 1;
        }
        assert!(checked >= 10);
    }
}
