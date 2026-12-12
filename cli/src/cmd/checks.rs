//! `pub static CHECKS`: `pr checks` (spec 4.5). Bucket mapping, exit codes and the row comparator ported from
//! `pkg/cmd/pr/checks` at the cli/cli v2.102.0 tag.
//!
//! Lane E. Ported from github.com/cli/cli (MIT, Copyright (c) 2019 GitHub Inc.): `pkg/cmd/pr/checks/{checks,
//! aggregate,output}.go` for the query selection, the duplicate elimination, the bucket mapping, the row
//! comparator and the exit codes, and Go's `sort.Slice` (pdqsort, BSD-3-Clause, Copyright 2009 The Go Authors)
//! for the order of equal elements.
//!
//! Things the spec summary got wrong and the source says (so the code follows the source):
//! - `--json` is NOT in API order. `aggregateChecks` first sorts the contexts by `startedAt`, newest first, with
//!   `sort.Slice` (unstable), drops duplicates, and only then exports. Equal start times keep Go's pdqsort order,
//!   so this file carries a faithful port of `sort.Slice` ([`gosort`]).
//! - The text order comes from a comparator that is not a strict weak order (`b0 == "pending" && b1 == "success"`
//!   never matches because the bucket is spelled `pass`). The result depends on the sort algorithm, so the same
//!   `gosort` runs it.
//! - In a pipe the table has no header and no summary, `cancel` prints as `fail`, and a failing check gives exit
//!   code 1 before a pending one gives 8. A cancelled check alone exits 0.
//! - `--watch` in a pipe prints `Refreshing checks status every N seconds. Press Ctrl+C to quit.`, a blank line,
//!   and the table, for every poll while something is pending, then the table again at the end (so a finished PR
//!   is its table twice, with no header: parity run PARITY-B, 31 cases). We print a block only when it changes
//!   (spec 1.3, a documented deviation), and the last block is the table twice, as gh's last two prints are.
//!
//! Deviations from the skeleton (listed in the lane report): the GraphQL query is built here (it fetches the PR's
//! `headRefName` and the rollup in ONE request, where gh needs two), so `gh::queries::pr_checks` is not used;
//! `isRequired` is not selected because `--required` is served by gh.
use crate::compat::args::{self, FlagSpec};
use crate::compat::types::{Change, Clock, Command, Fallback, Feature, Key, Out, Parsed, Reason, Repo, Res, Snapshot, Transport, WakeSpec};
use crate::render::json::{canonical, project, to_gh_string, validate_fields, CHECKS_FIELDS};
use crate::render::time::{elapsed, parse_rfc3339};
use serde_json::{json, Map, Value};

/// `gh pr checks <number|url>`: one GraphQL call on the head commit, `--watch` through `live::join`.
pub struct PrChecks;

/// The `pr checks` command, registered in `compat/registry.rs`.
pub static CHECKS: PrChecks = PrChecks;

const ZERO_TIME: &str = "0001-01-01T00:00:00Z";
/// Go's zero `time.Time` in seconds since the epoch.
const ZERO_SECS: i64 = -62_135_596_800;

/// The rollup query. Selection copied from `GH_DEBUG=api gh pr checks` at gh 2.102.0 (cli/cli, MIT), with the PR
/// lookup folded in; no `isRequired`. `event` is selected because github.com always supports it.
const QUERY: &str = "query PullRequestStatusChecks($owner: String!, $repo: String!, $number: Int!, $endCursor: String) {\
repository(owner: $owner, name: $repo) {pullRequest(number: $number) {headRefName,\
statusCheckRollup: commits(last: 1) {nodes {commit {statusCheckRollup {contexts(first:100,after:$endCursor) {\
nodes {__typename...on StatusContext {context,state,targetUrl,createdAt,description},\
...on CheckRun {name,checkSuite{workflowRun{event,workflow{name}}},status,conclusion,startedAt,completedAt,detailsUrl}},\
pageInfo{hasNextPage,endCursor}}}}}}}}}";

const FLAGS: &[FlagSpec] = &[
    args::REPO,
    args::JSON,
    FlagSpec { long: "interval", short: Some('i'), takes_value: true, repeatable: false },
    FlagSpec { long: "watch", short: None, takes_value: false, repeatable: false },
    FlagSpec { long: "fail-fast", short: None, takes_value: false, repeatable: false },
];

/// Default `--interval` of `pr checks --watch`.
const DEFAULT_INTERVAL: u64 = 10;

fn flag(name: &str) -> Fallback { Fallback(Reason::Flag(name.to_string())) }

// ---------------------------------------------------------------------------------------------------------------
// Go's sort.Slice

/// A port of Go's `sort.Slice` (`pdqsort_func` in `sort/zsortfunc.go`, Go 1.27). Equal elements end up in an order
/// that depends on the exact algorithm, and gh's output order depends on it, so this follows the Go source line by
/// line instead of using `slice::sort_by`.
mod gosort {
    struct Data<'a, T, F> {
        s: &'a mut [T],
        less: F,
    }

    #[derive(PartialEq, Clone, Copy)]
    enum Hint {
        Unknown,
        Increasing,
        Decreasing,
    }

    fn bits_len(n: usize) -> usize { (usize::BITS - n.leading_zeros()) as usize }

    /// Sort `s` in place like Go's `sort.Slice(s, func(i, j int) bool { return less(&s[i], &s[j]) })`.
    pub fn slice<T>(s: &mut [T], less: impl Fn(&T, &T) -> bool) {
        let n = s.len();
        let limit = bits_len(n);
        let mut d = Data { s, less };
        d.pdqsort(0, n, limit);
    }

    impl<T, F: Fn(&T, &T) -> bool> Data<'_, T, F> {
        fn lt(&self, i: usize, j: usize) -> bool { (self.less)(&self.s[i], &self.s[j]) }

        fn swap(&mut self, i: usize, j: usize) { self.s.swap(i, j) }

        fn insertion_sort(&mut self, a: usize, b: usize) {
            for i in a + 1..b {
                let mut j = i;
                while j > a && self.lt(j, j - 1) {
                    self.swap(j, j - 1);
                    j -= 1;
                }
            }
        }

        fn sift_down(&mut self, lo: usize, hi: usize, first: usize) {
            let mut root = lo;
            loop {
                let mut child = 2 * root + 1;
                if child >= hi {
                    break;
                }
                if child + 1 < hi && self.lt(first + child, first + child + 1) {
                    child += 1;
                }
                if !self.lt(first + root, first + child) {
                    return;
                }
                self.swap(first + root, first + child);
                root = child;
            }
        }

        fn heap_sort(&mut self, a: usize, b: usize) {
            let first = a;
            let lo = 0;
            let hi = b - a;
            let mut i = (hi as isize - 1) / 2;
            while i >= 0 {
                self.sift_down(i as usize, hi, first);
                i -= 1;
            }
            let mut i = hi as isize - 1;
            while i >= 0 {
                self.swap(first, first + i as usize);
                self.sift_down(lo, i as usize, first);
                i -= 1;
            }
        }

        fn pdqsort(&mut self, mut a: usize, mut b: usize, mut limit: usize) {
            const MAX_INSERTION: usize = 12;
            let mut was_balanced = true;
            let mut was_partitioned = true;
            loop {
                let length = b - a;
                if length <= MAX_INSERTION {
                    self.insertion_sort(a, b);
                    return;
                }
                if limit == 0 {
                    self.heap_sort(a, b);
                    return;
                }
                if !was_balanced {
                    self.break_patterns(a, b);
                    limit -= 1;
                }
                let (mut pivot, mut hint) = self.choose_pivot(a, b);
                if hint == Hint::Decreasing {
                    self.reverse_range(a, b);
                    pivot = (b - 1) - (pivot - a);
                    hint = Hint::Increasing;
                }
                if was_balanced && was_partitioned && hint == Hint::Increasing && self.partial_insertion_sort(a, b) {
                    return;
                }
                if a > 0 && !self.lt(a - 1, pivot) {
                    let mid = self.partition_equal(a, b, pivot);
                    a = mid;
                    continue;
                }
                let (mid, already) = self.partition(a, b, pivot);
                was_partitioned = already;
                let (left_len, right_len) = (mid - a, b - mid);
                let balance_threshold = length / 8;
                if left_len < right_len {
                    was_balanced = left_len >= balance_threshold;
                    self.pdqsort(a, mid, limit);
                    a = mid + 1;
                } else {
                    was_balanced = right_len >= balance_threshold;
                    self.pdqsort(mid + 1, b, limit);
                    b = mid;
                }
            }
        }

        fn partition(&mut self, a: usize, b: usize, pivot: usize) -> (usize, bool) {
            self.swap(a, pivot);
            let (mut i, mut j) = (a as isize + 1, b as isize - 1);
            while i <= j && self.lt(i as usize, a) {
                i += 1;
            }
            while i <= j && !self.lt(j as usize, a) {
                j -= 1;
            }
            if i > j {
                self.swap(j as usize, a);
                return (j as usize, true);
            }
            self.swap(i as usize, j as usize);
            i += 1;
            j -= 1;
            loop {
                while i <= j && self.lt(i as usize, a) {
                    i += 1;
                }
                while i <= j && !self.lt(j as usize, a) {
                    j -= 1;
                }
                if i > j {
                    break;
                }
                self.swap(i as usize, j as usize);
                i += 1;
                j -= 1;
            }
            self.swap(j as usize, a);
            (j as usize, false)
        }

        fn partition_equal(&mut self, a: usize, b: usize, pivot: usize) -> usize {
            self.swap(a, pivot);
            let (mut i, mut j) = (a as isize + 1, b as isize - 1);
            loop {
                while i <= j && !self.lt(a, i as usize) {
                    i += 1;
                }
                while i <= j && self.lt(a, j as usize) {
                    j -= 1;
                }
                if i > j {
                    break;
                }
                self.swap(i as usize, j as usize);
                i += 1;
                j -= 1;
            }
            i as usize
        }

        fn partial_insertion_sort(&mut self, a: usize, b: usize) -> bool {
            const MAX_STEPS: usize = 5;
            const SHORTEST_SHIFTING: usize = 50;
            let mut i = a + 1;
            for _ in 0..MAX_STEPS {
                while i < b && !self.lt(i, i - 1) {
                    i += 1;
                }
                if i == b {
                    return true;
                }
                if b - a < SHORTEST_SHIFTING {
                    return false;
                }
                self.swap(i, i - 1);
                if i - a >= 2 {
                    let mut j = i - 1;
                    while j >= 1 {
                        if !self.lt(j, j - 1) {
                            break;
                        }
                        self.swap(j, j - 1);
                        j -= 1;
                    }
                }
                if b - i >= 2 {
                    for j in i + 1..b {
                        if !self.lt(j, j - 1) {
                            break;
                        }
                        self.swap(j, j - 1);
                    }
                }
            }
            false
        }

        fn break_patterns(&mut self, a: usize, b: usize) {
            let length = b - a;
            if length >= 8 {
                let mut random = length as u64;
                let modulus = 1usize << bits_len(length);
                let mut idx = a + (length / 4) * 2 - 1;
                while idx <= a + (length / 4) * 2 + 1 {
                    random ^= random << 13;
                    random ^= random >> 7;
                    random ^= random << 17;
                    let mut other = (random as usize) & (modulus - 1);
                    if other >= length {
                        other -= length;
                    }
                    self.swap(idx, a + other);
                    idx += 1;
                }
            }
        }

        fn choose_pivot(&mut self, a: usize, b: usize) -> (usize, Hint) {
            const SHORTEST_NINTHER: usize = 50;
            const MAX_SWAPS: usize = 4 * 3;
            let l = b - a;
            let mut swaps = 0usize;
            let mut i = a + l / 4;
            let mut j = a + l / 4 * 2;
            let mut k = a + l / 4 * 3;
            if l >= 8 {
                if l >= SHORTEST_NINTHER {
                    i = self.median_adjacent(i, &mut swaps);
                    j = self.median_adjacent(j, &mut swaps);
                    k = self.median_adjacent(k, &mut swaps);
                }
                j = self.median(i, j, k, &mut swaps);
            }
            match swaps {
                0 => (j, Hint::Increasing),
                MAX_SWAPS => (j, Hint::Decreasing),
                _ => (j, Hint::Unknown),
            }
        }

        fn order2(&self, a: usize, b: usize, swaps: &mut usize) -> (usize, usize) {
            if self.lt(b, a) {
                *swaps += 1;
                return (b, a);
            }
            (a, b)
        }

        fn median(&self, a: usize, b: usize, c: usize, swaps: &mut usize) -> usize {
            let (a, b) = self.order2(a, b, swaps);
            let (b, c) = self.order2(b, c, swaps);
            let _ = c;
            let (_a, b) = self.order2(a, b, swaps);
            b
        }

        fn median_adjacent(&self, a: usize, swaps: &mut usize) -> usize { self.median(a - 1, a, a + 1, swaps) }

        fn reverse_range(&mut self, a: usize, b: usize) {
            let (mut i, mut j) = (a, b - 1);
            while i < j {
                self.swap(i, j);
                i += 1;
                j -= 1;
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Data

/// One context (a `CheckRun` or a `StatusContext`) as the rollup returns it.
struct Ctx {
    name: String,
    context: String,
    state: String,
    status: String,
    conclusion: String,
    started: i64,
    completed: i64,
    started_s: String,
    completed_s: String,
    details_url: String,
    target_url: String,
    description: String,
    event: String,
    workflow: String,
}

fn text_of(v: &Value, key: &str) -> Res<String> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(_) => Err(Fallback(Reason::Parse)),
    }
}

/// A GraphQL time as Go would print it back: null is the zero time; anything but plain `...Z` seconds is `Parse`
/// (a fraction or an offset would print differently from what we keep).
fn time_of(v: &Value, key: &str) -> Res<(String, i64)> {
    match v.get(key) {
        None | Some(Value::Null) => Ok((ZERO_TIME.to_string(), ZERO_SECS)),
        Some(Value::String(s)) if s.ends_with('Z') && !s.contains('.') => {
            let secs = parse_rfc3339(s).ok_or(Fallback(Reason::Parse))?;
            Ok((s.clone(), secs))
        }
        Some(_) => Err(Fallback(Reason::Parse)),
    }
}

impl Ctx {
    fn parse(node: &Value) -> Res<Ctx> {
        let (started_s, started) = time_of(node, "startedAt")?;
        let (completed_s, completed) = time_of(node, "completedAt")?;
        let run = node.get("checkSuite").and_then(|c| c.get("workflowRun")).filter(|v| v.is_object());
        Ok(Ctx {
            name: text_of(node, "name")?,
            context: text_of(node, "context")?,
            state: text_of(node, "state")?,
            status: text_of(node, "status")?,
            conclusion: text_of(node, "conclusion")?,
            started,
            completed,
            started_s,
            completed_s,
            details_url: text_of(node, "detailsUrl")?,
            target_url: text_of(node, "targetUrl")?,
            description: text_of(node, "description")?,
            event: match run {
                Some(r) => text_of(r, "event")?,
                None => String::new(),
            },
            workflow: match run.and_then(|r| r.get("workflow")).filter(|v| v.is_object()) {
                Some(w) => text_of(w, "name")?,
                None => String::new(),
            },
        })
    }
}

/// gh's `eliminateDuplicates`: newest first (Go's unstable sort), then the first of each `context`, or of each
/// `name/workflow/event`.
fn eliminate_duplicates(mut contexts: Vec<Ctx>) -> Vec<Ctx> {
    gosort::slice(&mut contexts, |a, b| a.started > b.started);
    let mut seen_checks = std::collections::BTreeSet::new();
    let mut seen_contexts = std::collections::BTreeSet::new();
    let mut unique = Vec::with_capacity(contexts.len());
    for c in contexts {
        let fresh = if !c.context.is_empty() {
            seen_contexts.insert(c.context.clone())
        } else {
            seen_checks.insert(format!("{}/{}/{}", c.name, c.workflow, c.event))
        };
        if fresh {
            unique.push(c);
        }
    }
    unique
}

/// gh's bucket for a state (`aggregateChecks`).
fn bucket_of(state: &str) -> &'static str {
    match state {
        "SUCCESS" => "pass",
        "SKIPPED" | "NEUTRAL" => "skipping",
        "ERROR" | "FAILURE" | "TIMED_OUT" | "ACTION_REQUIRED" => "fail",
        "CANCELLED" => "cancel",
        // "EXPECTED", "REQUESTED", "WAITING", "QUEUED", "PENDING", "IN_PROGRESS", "STALE", and anything new
        _ => "pending",
    }
}

/// The gh-shaped JSON of one check (`pr checks --json`), in the order of `contexts`.
fn check_item(c: &Ctx) -> Value {
    let state = if !c.state.is_empty() {
        c.state.clone()
    } else if c.status == "COMPLETED" {
        c.conclusion.clone()
    } else {
        c.status.clone()
    };
    let link = if c.details_url.is_empty() { c.target_url.clone() } else { c.details_url.clone() };
    let name = if c.name.is_empty() { c.context.clone() } else { c.name.clone() };
    let mut m = Map::new();
    m.insert("bucket".into(), json!(bucket_of(&state)));
    m.insert("completedAt".into(), json!(c.completed_s));
    m.insert("description".into(), json!(c.description));
    m.insert("event".into(), json!(c.event));
    m.insert("link".into(), json!(link));
    m.insert("name".into(), json!(name));
    m.insert("startedAt".into(), json!(c.started_s));
    m.insert("state".into(), json!(state));
    m.insert("workflow".into(), json!(c.workflow));
    // `elapsed` is not a field of the export; text mode derives it from the two times, kept out of sight here.
    m.insert("_elapsed".into(), json!(if c.started > ZERO_SECS && c.completed > ZERO_SECS && c.completed > c.started { c.completed - c.started } else { 0 }));
    Value::Object(m)
}

fn str_field<'a>(v: &'a Value, key: &str) -> &'a str { v.get(key).and_then(Value::as_str).unwrap_or("") }

/// gh's `printTable` comparator. Not a strict weak order (see the module docs): only `gosort` may run it.
fn row_less(a: &Value, b: &Value) -> bool {
    let (b0, n0, l0) = (str_field(a, "bucket"), str_field(a, "name"), str_field(a, "link"));
    let (b1, n1, l1) = (str_field(b, "bucket"), str_field(b, "name"), str_field(b, "link"));
    if b0 == b1 {
        if n0 == n1 { l0 < l1 } else { n0 < n1 }
    } else {
        b0 == "fail" || (b0 == "pending" && b1 == "success")
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Counts {
    failed: usize,
    passed: usize,
    pending: usize,
    skipping: usize,
    canceled: usize,
}

fn counts(s: &Snapshot) -> Counts {
    let mut c = Counts::default();
    for (_, v) in &s.items {
        match str_field(v, "bucket") {
            "pass" => c.passed += 1,
            "skipping" => c.skipping += 1,
            "fail" => c.failed += 1,
            "cancel" => c.canceled += 1,
            _ => c.pending += 1,
        }
    }
    c
}

/// gh's exit code: a failure wins over pending (8); a cancelled check alone is 0.
fn exit_code(c: &Counts) -> i32 {
    if c.failed > 0 {
        1
    } else if c.pending > 0 {
        8
    } else {
        0
    }
}

/// The tab rows of `printTable` for a pipe, sorted with gh's comparator.
fn table(items: &[(Key, Value)]) -> String { table_sorted(items, 1) }

/// `table` after `passes` sorts of the same slice. gh sorts `checks` in place, so the table it prints after its
/// watch loop is the already sorted slice sorted again; the comparator is not a strict weak order, so that second
/// sort moves rows (parity: snomiao/agent-yes#686 has 33 checks and a different second table).
fn table_sorted(items: &[(Key, Value)], passes: usize) -> String {
    let mut sorted: Vec<&Value> = items.iter().map(|(_, v)| v).collect();
    for _ in 0..passes {
        gosort::slice(&mut sorted, |a, b| row_less(a, b));
    }
    let mut out = String::new();
    for v in sorted {
        let bucket = match str_field(v, "bucket") {
            "cancel" => "fail",
            other => other,
        };
        let secs = v.get("_elapsed").and_then(Value::as_i64).unwrap_or(0);
        let elapsed = if secs > 0 { elapsed(secs) } else { "0".to_string() };
        out.push_str(&[str_field(v, "name"), bucket, &elapsed, str_field(v, "link"), str_field(v, "description")].join("\t"));
        out.push('\n');
    }
    out
}

fn pr_number(p: &Parsed) -> Res<u64> {
    let id = p.id().ok_or_else(|| flag("<id>"))?;
    let id = id.strip_prefix('#').unwrap_or(id);
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(flag("<id>"));
    }
    id.parse::<u64>().map_err(|_| flag("<id>"))
}

impl Command for PrChecks {
    fn feature(&self, p: &Parsed) -> Feature {
        if p.watch { Feature::PrChecksWatch } else if p.json.is_some() { Feature::PrChecksJson } else { Feature::PrChecksText }
    }

    fn parse(&self, argv: &[String]) -> Res<Parsed> {
        let p = Parsed::from_raw(args::parse(FLAGS, argv)?)?;
        // Every combination gh rejects with its own error message goes to gh.
        if p.raw.positionals.len() > 1 || (p.repo.is_some() && p.id().is_none()) {
            return Err(flag("<id>"));
        }
        if p.json.is_some() && p.watch {
            return Err(flag("watch"));
        }
        if p.fail_fast && !p.watch {
            return Err(flag("fail-fast"));
        }
        if p.raw.value("interval").is_some() && (!p.watch || p.interval_secs == Some(0)) {
            return Err(flag("interval"));
        }
        if let Some(fields) = &p.json {
            validate_fields(fields, CHECKS_FIELDS)?;
        }
        Ok(p)
    }

    fn fetch(&self, t: &dyn Transport, c: &dyn Clock, p: &Parsed, repo: &Repo) -> Res<Snapshot> {
        let number = pr_number(p)?;
        let mut contexts: Vec<Ctx> = Vec::new();
        let mut cursor = Value::Null;
        loop {
            let vars = json!({"owner": repo.owner, "repo": repo.name, "number": number, "endCursor": cursor});
            let data = t.graphql(QUERY, &vars)?;
            let pr = data.get("repository").and_then(|r| r.get("pullRequest")).filter(|v| v.is_object()).ok_or(Fallback(Reason::Parse))?;
            let commits = pr.get("statusCheckRollup").and_then(|c| c.get("nodes")).and_then(Value::as_array).ok_or(Fallback(Reason::Parse))?;
            // gh: "no commit found on the pull request" (an error, so gh prints it)
            let commit = commits.first().and_then(|n| n.get("commit")).ok_or(Fallback(Reason::Empty))?;
            // No rollup at all is "no checks reported on the branch": also gh's error.
            let rollup = commit.get("statusCheckRollup").filter(|v| v.is_object()).ok_or(Fallback(Reason::Empty))?;
            let page = rollup.get("contexts").filter(|v| v.is_object()).ok_or(Fallback(Reason::Parse))?;
            for node in page.get("nodes").and_then(Value::as_array).ok_or(Fallback(Reason::Parse))? {
                contexts.push(Ctx::parse(node)?);
            }
            let info = page.get("pageInfo");
            if info.and_then(|i| i.get("hasNextPage")).and_then(Value::as_bool).unwrap_or(false) {
                match info.and_then(|i| i.get("endCursor")).and_then(Value::as_str) {
                    Some(next) => cursor = json!(next),
                    None => return Err(Fallback(Reason::Parse)),
                }
            } else {
                break;
            }
        }
        if contexts.is_empty() {
            return Err(Fallback(Reason::Empty));
        }
        let items = eliminate_duplicates(contexts)
            .iter()
            .map(|c| {
                let item = check_item(c);
                let key = format!("{}\t{}\t{}", str_field(&item, "workflow"), str_field(&item, "name"), str_field(&item, "event"));
                (Key(key), item)
            })
            .collect();
        Ok(Snapshot { items, fetched_ms: c.now_ms() })
    }

    fn render(&self, s: &Snapshot, p: &Parsed, _c: &dyn Clock) -> Res<Out> {
        if s.items.is_empty() {
            return Err(Fallback(Reason::Empty));
        }
        if let Some(fields) = &p.json {
            let all: Vec<Value> = s.items.iter().map(|(_, v)| v.clone()).collect();
            let projected = project(&Value::Array(all), fields);
            return Ok(Out { stdout: to_gh_string(&canonical(&projected)), stderr: String::new(), code: 0 });
        }
        let c = counts(s);
        let mut stdout = String::new();
        if p.watch && c.pending != 0 {
            let secs = p.interval_secs.unwrap_or(DEFAULT_INTERVAL);
            stdout.push_str(&format!("Refreshing checks status every {secs} seconds. Press Ctrl+C to quit.\n\n"));
        }
        stdout.push_str(&table(&s.items));
        // gh leaves the loop and prints the table once more (it leaves the alternate screen first, so on a screen the
        // last table stays). In a pipe that is the table twice, the second time from the slice the first print
        // sorted in place: so a finished PR is its table and then that table sorted again, and so is the last block
        // of a watch that ends (nothing pending, or `--fail-fast` on the first failure).
        if p.watch && (c.pending == 0 || (p.fail_fast && c.failed > 0)) {
            stdout.push_str(&table_sorted(&s.items, 2));
        }
        Ok(Out { stdout, stderr: String::new(), code: exit_code(&c) })
    }

    fn wake(&self, p: &Parsed, _repo: &Repo) -> Option<WakeSpec> {
        if !p.watch {
            return None;
        }
        Some(WakeSpec { kinds: &["check", "pr", "touch"], predicate: wakes_checks, safety_poll_secs: DEFAULT_INTERVAL })
    }

    /// `pr checks` has no `--follow`: nothing to diff.
    fn diff(&self, _prev: &Snapshot, _next: &Snapshot, _p: &Parsed) -> Vec<Change> { Vec::new() }

    fn is_pending(&self, s: &Snapshot) -> bool { counts(s).pending > 0 }
}

/// Whether a hub event (already for our repo and one of our kinds) concerns the PR being watched.
///
/// - `check`: its `prs` list holds the PR. A check event with an empty list (a fork's run, or a branch without a PR
///   we can see) also wakes: the predicate has no head sha to compare, a refetch is one GraphQL point, and the
///   debounce merges bursts.
/// - `pr` and `touch`: the event's `number` is the PR (a `touch` for a run has none, and is ignored).
fn wakes_checks(ev: &Value, p: &Parsed) -> bool {
    let Ok(n) = pr_number(p) else { return false };
    match ev.get("kind").and_then(Value::as_str) {
        Some("check") => match ev.get("prs").and_then(Value::as_array) {
            Some(prs) => prs.is_empty() || prs.iter().any(|x| x.as_u64() == Some(n)),
            None => true,
        },
        Some("pr") | Some("touch") => ev.get("number").and_then(Value::as_u64) == Some(n),
        _ => false,
    }
}

#[cfg(test)]
mod tests;
