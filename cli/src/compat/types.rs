//! The shared contract of the gh-compatible commands (spec section 3, "Shared types first").
//!
//! Lane B (skeleton). Every other lane codes against these types and does not edit this file; if a lane needs
//! a change here it adapts locally and says so in its report. Each item names who produces and who consumes it.
//!
//! How the open types are shaped (decisions the lanes rely on):
//! - `Raw`: the output of `args::parse`, flags by long name without dashes. `Parsed`: `Raw` plus the common flags
//!   (`-R`, `--json`, `-L`, follow/watch options) already decoded by `Parsed::from_raw`.
//! - `Snapshot`: `items` in the order gh prints them, each a `Key` plus the gh-shaped JSON object of the item
//!   with every whitelisted field present (`render` projects from it); `fetched_ms` is the clock at fetch time.
//! - `Key`: the bare number or run id as text (`"12"`), so `Change::Remove` prints it as is.
//! - `Row`: one item as the follow stream prints it (tab row without marker or newline, and the canonical JSON).
//!   Join decides `+` (new) vs `~` (changed) for `Change::Upsert` by remembering which keys it has emitted.

use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

#[allow(unused_imports)] // NoStore is part of the shared contract; commands use it from 0.6
pub use crate::cache::{NoStore, Store};

/// A GitHub repo. Produced by `repo::resolve`, consumed by every command's `fetch` and `wake`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    /// Original case; compare lowercase (see `same_as`).
    pub owner: String,
    pub name: String,
}

impl Repo {
    /// `owner/name` in its original case. Used in URLs and in the trace.
    pub fn full(&self) -> String { format!("{}/{}", self.owner, self.name) }

    /// Case-insensitive comparison with an `owner/name` string such as the `repo` field of a hub event.
    pub fn same_as(&self, full_name: &str) -> bool { self.full().eq_ignore_ascii_case(full_name) }
}

/// Why a command is not served and gh runs instead. Produced anywhere on the fast path, consumed by the
/// dispatcher (`GH_LIVE_TRACE=1` prints it) and by the passthrough tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// An unknown flag, a flag served only by gh, or a bad value (the flag as typed, or the long name).
    Flag(String),
    Tty,
    Web,
    Template,
    Jq,
    Host,
    Repo,
    Owner,
    /// The feature is not in `gate::GRADUATED` (and `GH_LIVE_EXPERIMENTAL` is unset).
    Gate(Feature),
    NoToken,
    /// An empty result in text mode: gh prints its own message.
    Empty,
    /// A non-2xx status from GitHub.
    Http(u16),
    /// A body that did not have the expected shape.
    Parse,
    Hub,
    Disabled,
    /// Skeleton stub that is not implemented yet (the string says which). Lanes remove every use of this.
    Todo(&'static str),
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reason::Flag(s) => write!(f, "flag {s}"),
            Reason::Gate(feature) => write!(f, "gate {}", feature.name()),
            Reason::Http(code) => write!(f, "http {code}"),
            Reason::Todo(what) => write!(f, "not implemented: {what}"),
            other => write!(f, "{}", format!("{other:?}").to_ascii_lowercase()),
        }
    }
}

/// "Exec real gh with the original argv." Returned wherever the fast path gives up before printing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fallback(pub Reason);

impl From<Reason> for Fallback {
    fn from(r: Reason) -> Self { Fallback(r) }
}

pub type Res<T> = Result<T, Fallback>;

/// An output format that can be served. `gate::GRADUATED` lists the ones that have passed the parity gate.
/// Produced by `Command::feature`, consumed by `gate::allowed` and `Reason::Gate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Feature {
    PrListText, PrListJson, IssueListText, IssueListJson, RunListText, RunListJson,
    PrViewJson, IssueViewJson, RunViewJson,
    PrViewText, IssueViewText, RunViewText, RunWatch, PrChecksJson,
    PrChecksText, PrChecksWatch, NoArgPr, JqSubset, FollowText, FollowJson,
}

impl Feature {
    /// All twenty variants, in the spec's order. For tests and for listing in the trace.
    pub const ALL: [Feature; 20] = [
        Feature::PrListText, Feature::PrListJson, Feature::IssueListText, Feature::IssueListJson,
        Feature::RunListText, Feature::RunListJson, Feature::PrViewJson, Feature::IssueViewJson,
        Feature::RunViewJson, Feature::PrViewText, Feature::IssueViewText, Feature::RunViewText,
        Feature::RunWatch, Feature::PrChecksJson, Feature::PrChecksText, Feature::PrChecksWatch,
        Feature::NoArgPr, Feature::JqSubset, Feature::FollowText, Feature::FollowJson,
    ];

    /// The variant name as text, for `GH_LIVE_TRACE` and parity reports.
    pub fn name(self) -> String { format!("{self:?}") }
}

/// A REST response. Produced by `Transport::rest`, consumed by the commands (and their ETag handling).
#[derive(Debug, Clone, PartialEq)]
pub struct RestResp {
    pub status: u16,
    pub etag: Option<String>,
    /// `Value::Null` for a 304.
    pub body: Value,
    /// The `rel="next"` URL of the `Link` header, as sent.
    pub link_next: Option<String>,
    /// `x-ratelimit-remaining`.
    pub rl_remaining: Option<u32>,
    /// `retry-after` in seconds.
    pub retry_after: Option<u64>,
}

/// How a command talks to GitHub. Implemented by `gh::http::UreqTransport` (lane C) and by the test fakes
/// (lane I); consumed by every `Command::fetch` and by `live::join`.
pub trait Transport: Send + Sync {
    fn graphql(&self, query: &str, vars: &Value) -> Res<Value>;
    /// 304 => status 304, body Null. Any other non-2xx is `Fallback(Http(code))`.
    fn rest(&self, path: &str, etag: Option<&str>) -> Res<RestResp>;
    fn rest_paged(&self, path: &str, max_items: usize) -> Res<Vec<Value>>;
}

/// Wall-clock source in milliseconds since the epoch. Implemented by `render::time::{SystemClock, FixedClock}`;
/// consumed by `fetch`, `render` and `live::join`. `Send + Sync` so a fetch thread can hold `&dyn Clock`.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
}

/// What a served command produced: printed (stdout, then stderr) and returned only at the end.
/// Produced by `Command::render` and `live::join`; consumed by the dispatcher.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Out {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
}

/// The result of `args::parse`: flags by long name (no dashes), in command-line order. Produced by
/// `args::parse`, consumed by `Parsed::from_raw`, `repo::resolve` and the commands for their own flags.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Raw {
    /// Value flags: long name => every value given (last wins for non-repeatable flags).
    pub values: BTreeMap<String, Vec<String>>,
    /// Boolean flags that were present, by long name.
    pub switches: BTreeSet<String>,
    /// Positional arguments after the subcommand (everything after `--` included), in order.
    pub positionals: Vec<String>,
}

impl Raw {
    /// The last value given for a flag.
    pub fn value(&self, long: &str) -> Option<&str> {
        self.values.get(long).and_then(|v| v.last()).map(String::as_str)
    }

    /// Every value given for a repeatable flag.
    pub fn all(&self, long: &str) -> &[String] {
        self.values.get(long).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Whether a boolean flag was present.
    pub fn has(&self, long: &str) -> bool { self.switches.contains(long) }

    /// `-R/--repo`, verbatim.
    pub fn repo_flag(&self) -> Option<&str> { self.value("repo") }
}

/// `--follow` options (gh-live only). Produced by `Parsed::from_raw`, consumed by `live::join`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FollowOpts {
    /// `--timeout S`: exit 124 after this many seconds.
    pub timeout_secs: Option<u64>,
    /// `--count N`: stop after N emitted rows.
    pub count: Option<usize>,
}

/// A command line that passed the strict flag table. Produced by `Command::parse` (via `Parsed::from_raw`),
/// consumed by `feature`, `fetch`, `render`, `wake`, `diff` and `live::join`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Parsed {
    /// Every flag and positional as parsed; commands read their own flags (`-s`, `-B`, `-b` ...) from here.
    pub raw: Raw,
    /// `-R/--repo` as typed.
    pub repo: Option<String>,
    /// `--json f1,f2` split on commas; None means text output.
    pub json: Option<Vec<String>>,
    /// `-L/--limit`; None when absent (the command's default applies: 30 pr/issue, 20 run).
    pub limit: Option<usize>,
    /// `--follow`, with its `--timeout` and `--count`; None when not following.
    pub follow: Option<FollowOpts>,
    /// `--watch` (pr checks).
    pub watch: bool,
    /// `-i/--interval` in seconds.
    pub interval_secs: Option<u64>,
    pub exit_status: bool,
    pub fail_fast: bool,
}

impl Parsed {
    /// Decode the common flags from `raw`. A malformed number or an empty `--json` field is `Fallback(Flag)`.
    /// Command-specific flags stay in `raw`; a command's `parse` calls `args::parse` and then this.
    pub fn from_raw(raw: Raw) -> Res<Parsed> {
        let number = |long: &str| -> Res<Option<u64>> {
            match raw.value(long) {
                None => Ok(None),
                // gh's int flags are signed 64-bit: above i64::MAX gh reports "value out of range" (exit 1).
                Some(v) => v.parse::<i64>().ok().and_then(|n| u64::try_from(n).ok()).map(Some)
                    .ok_or_else(|| Fallback(Reason::Flag(long.to_string()))),
            }
        };
        // gh accumulates a repeated --json into the union of the fields; we hand that case to gh.
        if raw.all("json").len() > 1 { return Err(Fallback(Reason::Flag("json".into()))); }
        let json = match raw.value("json") {
            None => None,
            Some(v) => {
                // No trimming: gh rejects " title" as an unknown field, so a padded name must not validate.
                let fields: Vec<String> = v.split(',').map(str::to_string).collect();
                if fields.iter().any(String::is_empty) { return Err(Fallback(Reason::Flag("json".into()))); }
                Some(fields)
            }
        };
        let limit = number("limit")?.map(|n| n as usize);
        let follow = if raw.has("follow") {
            Some(FollowOpts { timeout_secs: number("timeout")?, count: number("count")?.map(|n| n as usize) })
        } else {
            None
        };
        Ok(Parsed {
            repo: raw.repo_flag().map(str::to_string),
            json,
            limit,
            follow,
            watch: raw.has("watch"),
            interval_secs: number("interval")?,
            exit_status: raw.has("exit-status"),
            fail_fast: raw.has("fail-fast"),
            raw,
        })
    }

    /// The first positional (a PR number or URL, an issue number, a run id).
    pub fn id(&self) -> Option<&str> { self.raw.positionals.first().map(String::as_str) }
}

/// Identity of an item across snapshots: the bare PR or issue number, or the run databaseId, as text.
/// Produced by `fetch` (inside `Snapshot`) and `diff`, consumed by `live::diff` and `live::join`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key(pub String);

/// One item as `--follow` prints it. Produced by a command's `diff`, consumed by `live::join`.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// The tab-separated text row of the normal text format, without marker and newline.
    pub text: String,
    /// The canonical (gh-shaped, projected to the requested `--json` fields) JSON of the item.
    pub json: Value,
}

/// What a fetch returned. Produced by `Command::fetch`, consumed by `render`, `diff`, `is_pending`, `join`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Snapshot {
    /// In the order gh prints them. Each value is the gh-shaped JSON object with every whitelisted field.
    pub items: Vec<(Key, Value)>,
    /// `Clock::now_ms()` when the fetch finished (relative-time rendering and "behind" checks use it).
    pub fetched_ms: i64,
}

/// One difference between two snapshots. Produced by `Command::diff` and `live::diff`, consumed by `join`.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// New or changed; join prints `+` for a key it has not emitted yet and `~` otherwise.
    Upsert(Key, Row),
    /// The item left the filter (printed as `-` and the key).
    Remove(Key),
}

/// What wakes a watch. Produced by `Command::wake`, consumed by `live::join`.
#[derive(Clone, Copy)]
pub struct WakeSpec {
    /// Hub event kinds that can matter (`pr`, `check`, `touch` ...).
    pub kinds: &'static [&'static str],
    /// Whether this event (already known to be for our repo and kind) concerns the watched item.
    pub predicate: fn(&Value, &Parsed) -> bool,
    /// Default safety poll interval in seconds (60 pr/issue list, 10 run list, ...).
    pub safety_poll_secs: u64,
}

/// A command (`pr list`, `run view` ...). Implemented by the unit structs in `cmd/*` (lanes D, E), registered in
/// `registry.rs`, consumed by the dispatcher and `live::join`.
pub trait Command: Sync {
    /// Which output format this invocation needs, for the graduation gate.
    fn feature(&self, p: &Parsed) -> Feature;
    /// Strict flag table; an unknown flag is `Fallback(Flag)`. `argv` is what follows the subcommand.
    fn parse(&self, argv: &[String]) -> Res<Parsed>;
    fn fetch(&self, t: &dyn Transport, c: &dyn Clock, p: &Parsed, repo: &Repo) -> Res<Snapshot>;
    /// Exit code in `Out.code`.
    fn render(&self, s: &Snapshot, p: &Parsed, c: &dyn Clock) -> Res<Out>;
    /// None means not watchable.
    fn wake(&self, p: &Parsed, repo: &Repo) -> Option<WakeSpec>;
    fn diff(&self, prev: &Snapshot, next: &Snapshot, p: &Parsed) -> Vec<Change>;
    /// Drives the pending poll (a run in progress, a check pending, `mergeable == UNKNOWN`).
    fn is_pending(&self, s: &Snapshot) -> bool;
}

/// The hub's `hello` frame. Produced by the stream task in `live::join`, consumed inside `WakeMsg::Hello`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    /// Oldest seq the hub still keeps.
    pub first: u64,
    /// Newest seq.
    pub last: u64,
    /// The replay was capped; reconnect to get the rest.
    pub more: bool,
    /// None on a hub that does not send one yet.
    pub epoch: Option<String>,
}

/// A message on the wake channel. Produced by the stream task (or by tests), consumed by `live::join::run`.
#[derive(Debug, Clone, PartialEq)]
pub enum WakeMsg {
    Event { seq: u64, ev: Value },
    Hello(Hello),
    /// The stream ended (error, close or unauthorized).
    Closed,
    /// The safety-poll timer fired.
    Tick,
}

/// Which watch this is. Part of `Config`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `--follow` on a list: prints the snapshot, then one line per change, until Ctrl-C, timeout or count.
    Follow,
    /// `run watch` / `pr checks --watch`: reprints on change, ends when the item is done.
    Watch,
}

/// Whether the hub stream is used. Produced by the watch command (`fast_owner` and a key), consumed by `join`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Stream,
    /// No stream: poll with gh's own intervals.
    PollOnly,
}

/// Everything `live::join::run` needs besides the transport, wake channel, clock and writer. Produced by the
/// watch command (from `Parsed` and the spec's default intervals), consumed by `live::join`.
#[derive(Clone, Copy)]
pub struct Config<'a> {
    pub command: &'a dyn Command,
    pub parsed: &'a Parsed,
    pub repo: &'a Repo,
    pub kind: Kind,
    pub mode: Mode,
    /// Safety poll interval; the spec's per-command default when the user gave none.
    pub poll_secs: u64,
    /// Poll interval while something is pending: `min(poll_secs, pending_poll_secs)`.
    pub pending_poll_secs: u64,
    /// Wait this long after the last wake event before refetching (150 ms).
    pub debounce_ms: u64,
    /// Settling retries after an event-triggered refetch with an empty diff (2 s and 4 s after the first).
    pub settle_ms: [u64; 2],
    /// How long to wait for the hub's hello before degrading to polling (1500 ms).
    pub hello_timeout_ms: u64,
    /// Consecutive failed fetches after the first output before giving up with exit 1 (5).
    pub max_failures: u32,
}

impl<'a> Config<'a> {
    /// The spec's defaults (150 ms debounce, 2 s / 4 s settle, 1.5 s hello wait, 10 s pending poll, 5 failures).
    pub fn new(command: &'a dyn Command, parsed: &'a Parsed, repo: &'a Repo, kind: Kind, mode: Mode, poll_secs: u64) -> Self {
        Config {
            command, parsed, repo, kind, mode, poll_secs,
            pending_poll_secs: 10, debounce_ms: 150, settle_ms: [2000, 4000], hello_timeout_ms: 1500, max_failures: 5,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(values: &[(&str, &str)], switches: &[&str], pos: &[&str]) -> Raw {
        let mut r = Raw::default();
        for (k, v) in values { r.values.entry(k.to_string()).or_default().push(v.to_string()); }
        r.switches = switches.iter().map(|s| s.to_string()).collect();
        r.positionals = pos.iter().map(|s| s.to_string()).collect();
        r
    }

    #[test]
    fn repo_names() {
        let r = Repo { owner: "SnoMiao".into(), name: "Otoji".into() };
        assert_eq!(r.full(), "SnoMiao/Otoji");
        assert!(r.same_as("snomiao/otoji"));
        assert!(!r.same_as("snomiao/other"));
    }

    #[test]
    fn features_are_twenty_and_distinct() {
        let set: std::collections::HashSet<_> = Feature::ALL.iter().collect();
        assert_eq!(set.len(), 20);
        assert_eq!(Feature::PrChecksText.name(), "PrChecksText");
    }

    #[test]
    fn reasons_read_well_in_a_trace() {
        assert_eq!(Fallback(Reason::Http(404)).0.to_string(), "http 404");
        assert_eq!(Reason::Gate(Feature::RunWatch).to_string(), "gate RunWatch");
        assert_eq!(Reason::Flag("--bogus".into()).to_string(), "flag --bogus");
        assert_eq!(Reason::Owner.to_string(), "owner");
    }

    #[test]
    fn parsed_decodes_the_common_flags() {
        let p = Parsed::from_raw(raw(&[("repo", "a/b"), ("json", "number, title"), ("limit", "30")], &[], &["7"])).unwrap();
        assert_eq!(p.repo.as_deref(), Some("a/b"));
        // Not trimmed: gh rejects " title" as an unknown field, so validation must see the padded name.
        assert_eq!(p.json.as_deref(), Some(&["number".to_string(), " title".to_string()][..]));
        assert_eq!(p.limit, Some(30));
        assert_eq!(p.id(), Some("7"));
        assert!(p.follow.is_none() && !p.watch && !p.exit_status);

        let p = Parsed::from_raw(raw(&[("timeout", "5"), ("count", "3"), ("interval", "2")], &["follow", "exit-status", "fail-fast", "watch"], &[])).unwrap();
        assert_eq!(p.follow, Some(FollowOpts { timeout_secs: Some(5), count: Some(3) }));
        assert_eq!(p.interval_secs, Some(2));
        assert!(p.watch && p.exit_status && p.fail_fast);
    }

    #[test]
    fn parsed_rejects_bad_numbers_and_empty_json_fields() {
        for r in [raw(&[("limit", "x")], &[], &[]), raw(&[("json", "a,,b")], &[], &[]), raw(&[("json", "")], &[], &[]), raw(&[("interval", "-1")], &[], &[])] {
            assert!(matches!(Parsed::from_raw(r), Err(Fallback(Reason::Flag(_)))));
        }
    }

    #[test]
    fn raw_reads_the_last_value() {
        let r = raw(&[("label", "a"), ("label", "b")], &["web"], &[]);
        assert_eq!(r.value("label"), Some("b"));
        assert_eq!(r.all("label"), ["a", "b"]);
        assert!(r.all("none").is_empty() && r.has("web") && !r.has("x"));
    }
}
