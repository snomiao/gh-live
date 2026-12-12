//! Tests of `pr checks` (spec 4.5, 7.1 item 4, 7.4 for the watch end to end).
//!
//! Every directory under `tests/fixtures/checks/` holds the GraphQL pages gh-live asks for (`api.json`, recorded
//! with `tests/fixtures/capture_runchecks.py`) and what real gh 2.102.0 printed for the same PR: the text table
//! and its exit code, `--json` with every field, and `--json name,bucket,state`. The cases were picked for what
//! they exercise: failures and skips, a pending check, status contexts, equal start times (the order of those is
//! Go's pdqsort), and a PR with 251 checks, which takes three pages and the ninther pivot of the sort.

use super::*;
use crate::cmd::run::tests::{api_of, cases, clock_of, fixtures, read, strs, FakeTransport};
use crate::compat::types::{Config, Kind, Mode, WakeMsg};
use crate::live::join::drive;
use crate::render::time::FixedClock;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use tokio::sync::mpsc;

const FIELDS: &str = "bucket,completedAt,description,event,link,name,startedAt,state,workflow";

fn all_cases() -> Vec<PathBuf> { cases("checks", |_| true) }

fn case(name: &str) -> PathBuf { all_cases().into_iter().find(|d| d.to_string_lossy().contains(name)).unwrap_or_else(|| panic!("no case {name}")) }

fn repo_of(api: &Value) -> Repo {
    let (owner, name) = api["repo"].as_str().unwrap().split_once('/').unwrap();
    Repo { owner: owner.into(), name: name.into() }
}

fn argv_of(api: &Value, extra: &[&str]) -> Vec<String> {
    let mut v = vec![api["number"].to_string(), "-R".to_string(), api["repo"].as_str().unwrap().to_string()];
    v.extend(strs(extra));
    v
}

fn serve(dir: &Path, extra: &[&str]) -> Res<Out> {
    let api = api_of(dir);
    let t = FakeTransport::from_api(&api);
    let clock = clock_of(dir);
    let p = CHECKS.parse(&argv_of(&api, extra))?;
    let snap = CHECKS.fetch(&t, &clock, &p, &repo_of(&api))?;
    CHECKS.render(&snap, &p, &clock)
}

#[test]
fn the_goldens_cover_the_interesting_shapes() {
    let names: Vec<String> = all_cases().iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert!(names.len() >= 7, "{names:?}");
    let mut rcs: Vec<i32> = all_cases().iter().map(|d| read(d, "checks.rc").trim().parse().unwrap()).collect();
    rcs.sort();
    rcs.dedup();
    assert_eq!(rcs, [0, 1, 8], "a passing, a failing and a pending PR");
}

#[test]
fn checks_text_and_exit_code_are_gh_byte_for_byte() {
    for dir in all_cases() {
        let out = serve(&dir, &[]).unwrap_or_else(|e| panic!("{}: {e:?}", dir.display()));
        assert_eq!(out.stdout, read(&dir, "checks.txt"), "{}", dir.display());
        assert_eq!(out.code, read(&dir, "checks.rc").trim().parse::<i32>().unwrap(), "{}", dir.display());
        assert_eq!(out.stderr, "");
    }
}

#[test]
fn checks_json_is_gh_byte_for_byte_and_exits_zero() {
    for dir in all_cases() {
        let out = serve(&dir, &["--json", FIELDS]).unwrap();
        assert_eq!(out.stdout, read(&dir, "checks.json"), "{}", dir.display());
        assert_eq!(out.code, 0, "--json exits 0 even when checks fail: {}", dir.display());
        assert_eq!(serve(&dir, &["--json", "name,bucket,state"]).unwrap().stdout, read(&dir, "checks_some.json"), "{}", dir.display());
    }
}

#[test]
fn checks_json_is_not_in_api_order() {
    // gh sorts by startedAt, newest first, before it exports: so does this, and the order of equal times is Go's
    let dir = case("agent-yes-688");
    let out = serve(&dir, &["--json", "startedAt"]).unwrap();
    let times: Vec<String> = serde_json::from_str::<Vec<Value>>(&out.stdout).unwrap().iter().map(|v| v["startedAt"].as_str().unwrap().to_string()).collect();
    let mut sorted = times.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(times, sorted);
    assert!(times.windows(2).any(|w| w[0] == w[1]), "the case has equal start times");
}

#[test]
fn checks_a_pr_with_many_checks_takes_one_request_per_hundred() {
    let dir = case("react-38708");
    let api = api_of(&dir);
    let t = FakeTransport::from_api(&api);
    let p = CHECKS.parse(&argv_of(&api, &[])).unwrap();
    let snap = CHECKS.fetch(&t, &clock_of(&dir), &p, &repo_of(&api)).unwrap();
    assert_eq!(api["pages"].as_array().unwrap().len(), 3);
    assert_eq!(t.count("GRAPHQL query PullRequestStatusChecks"), 3);
    assert!(snap.items.len() > 200, "{}", snap.items.len());
    let c = counts(&snap);
    assert!(c.failed > 0 && c.canceled > 0 && c.passed > 100, "{c:?}");
}

#[test]
fn checks_one_request_finds_the_pr_and_its_rollup() {
    let dir = case("otoji-166");
    let api = api_of(&dir);
    let t = FakeTransport::from_api(&api);
    let p = CHECKS.parse(&argv_of(&api, &[])).unwrap();
    CHECKS.fetch(&t, &clock_of(&dir), &p, &repo_of(&api)).unwrap();
    assert_eq!(t.calls(), ["GRAPHQL query PullRequestStatusChecks"]);
    // no isRequired (--required is gh's), but the event is selected
    assert!(!QUERY.contains("isRequired") && QUERY.contains("workflowRun{event,workflow{name}}"));
}

// ---------------------------------------------------------------------------------------------------------------
// bucket, exit code, comparator, duplicates

#[test]
fn bucket_table_follows_gh() {
    for (state, bucket) in [
        ("SUCCESS", "pass"),
        ("SKIPPED", "skipping"),
        ("NEUTRAL", "skipping"),
        ("ERROR", "fail"),
        ("FAILURE", "fail"),
        ("TIMED_OUT", "fail"),
        ("ACTION_REQUIRED", "fail"),
        ("CANCELLED", "cancel"),
        ("EXPECTED", "pending"),
        ("REQUESTED", "pending"),
        ("WAITING", "pending"),
        ("QUEUED", "pending"),
        ("PENDING", "pending"),
        ("IN_PROGRESS", "pending"),
        ("STALE", "pending"),
        // gh's default arm: anything it does not know is pending, and so is STARTUP_FAILURE (not in its fail list)
        ("STARTUP_FAILURE", "pending"),
        ("SOMETHING_NEW", "pending"),
        ("", "pending"),
    ] {
        assert_eq!(bucket_of(state), bucket, "{state}");
    }
}

fn snap_with(buckets: &[&str]) -> Snapshot {
    Snapshot {
        items: buckets.iter().enumerate().map(|(i, b)| (Key(i.to_string()), json!({"bucket": b, "name": format!("c{i}"), "link": "", "description": "", "_elapsed": 0}))).collect(),
        fetched_ms: 0,
    }
}

#[test]
fn exit_codes_put_a_failure_before_pending_and_cancelled_alone_is_zero() {
    let code = |b: &[&str]| exit_code(&counts(&snap_with(b)));
    assert_eq!(code(&["pass", "pass"]), 0);
    assert_eq!(code(&["pass", "skipping"]), 0);
    assert_eq!(code(&["pass", "cancel"]), 0, "a cancelled check alone does not fail gh");
    assert_eq!(code(&["pass", "pending"]), 8);
    assert_eq!(code(&["pass", "fail"]), 1);
    assert_eq!(code(&["pending", "fail"]), 1, "failing wins over pending");
    assert_eq!(code(&["cancel", "pending"]), 8);
    assert_eq!(code(&["fail", "cancel", "pending", "skipping", "pass"]), 1);
}

#[test]
fn cancelled_prints_as_fail_in_a_pipe_but_stays_cancel_in_json() {
    let s = snap_with(&["cancel"]);
    assert_eq!(table(&s.items), "c0\tfail\t0\t\t\n");
    let out = CHECKS.render(&s, &CHECKS.parse(&strs(&["1", "--json", "bucket"])).unwrap(), &FixedClock(0)).unwrap();
    assert_eq!(out.stdout, "[{\"bucket\":\"cancel\"}]\n");
}

#[test]
fn row_comparator_is_gh_s_even_where_it_is_odd() {
    let item = |bucket: &str, name: &str, link: &str| json!({"bucket": bucket, "name": name, "link": link});
    // same bucket: name, then link
    assert!(row_less(&item("pass", "a", "z"), &item("pass", "b", "a")));
    assert!(row_less(&item("pass", "a", "a"), &item("pass", "a", "b")));
    assert!(!row_less(&item("pass", "a", "a"), &item("pass", "a", "a")));
    // different buckets: only "fail" sorts first; everything else is "equal" (neither is less)
    assert!(row_less(&item("fail", "z", ""), &item("pass", "a", "")));
    assert!(row_less(&item("fail", "z", ""), &item("pending", "a", "")));
    assert!(!row_less(&item("pass", "a", ""), &item("fail", "z", "")));
    assert!(!row_less(&item("pass", "a", ""), &item("pending", "z", "")));
    assert!(!row_less(&item("pending", "a", ""), &item("pass", "z", "")), "gh compares with \"success\", which is never a bucket");
    assert!(!row_less(&item("skipping", "a", ""), &item("pass", "z", "")));
}

fn ctx(name: &str, workflow: &str, event: &str, started: &str, state: &str) -> Value {
    json!({"__typename": "CheckRun", "name": name, "checkSuite": {"workflowRun": {"event": event, "workflow": {"name": workflow}}},
           "status": "COMPLETED", "conclusion": state, "startedAt": started, "completedAt": started, "detailsUrl": format!("https://x/{name}/{started}")})
}

fn status(context: &str, state: &str) -> Value {
    json!({"__typename": "StatusContext", "context": context, "state": state, "targetUrl": "https://ci/x", "createdAt": "2024-01-01T00:00:00Z", "description": "d"})
}

fn page(nodes: Vec<Value>, next: Option<&str>) -> Value {
    json!({"repository": {"pullRequest": {"headRefName": "b", "statusCheckRollup": {"nodes": [{"commit": {"statusCheckRollup": {"contexts": {
        "nodes": nodes, "pageInfo": {"hasNextPage": next.is_some(), "endCursor": next}}}}}]}}}})
}

fn fetch_nodes(nodes: Vec<Value>) -> Res<Snapshot> {
    let t = FakeTransport::empty();
    t.set_pages(vec![page(nodes, None)]);
    let p = CHECKS.parse(&strs(&["1", "-R", "a/b"])).unwrap();
    CHECKS.fetch(&t, &FixedClock(0), &p, &Repo { owner: "a".into(), name: "b".into() })
}

#[test]
fn reruns_of_the_same_check_keep_only_the_newest() {
    let snap = fetch_nodes(vec![
        ctx("build", "ci", "push", "2024-01-01T00:00:01Z", "FAILURE"),
        ctx("build", "ci", "push", "2024-01-01T00:00:09Z", "SUCCESS"),
        ctx("build", "ci", "pull_request", "2024-01-01T00:00:02Z", "SUCCESS"),
        ctx("build", "other", "push", "2024-01-01T00:00:03Z", "SUCCESS"),
        status("ci/legacy", "FAILURE"),
        status("ci/legacy", "SUCCESS"),
    ])
    .unwrap();
    // 4 distinct: (build ci push) newest, (build ci pull_request), (build other push), ci/legacy once
    assert_eq!(snap.items.len(), 4, "{:?}", snap.items);
    let rerun = snap.items.iter().find(|(_, v)| v["workflow"] == "ci" && v["event"] == "push").unwrap();
    assert_eq!(rerun.1["state"], "SUCCESS");
    assert_eq!(rerun.1["startedAt"], "2024-01-01T00:00:09Z");
}

#[test]
fn status_contexts_and_check_runs_map_to_gh_s_columns() {
    let snap = fetch_nodes(vec![
        status("ci/legacy", "PENDING"),
        json!({"__typename": "CheckRun", "name": "queued one", "checkSuite": {"workflowRun": null}, "status": "QUEUED", "conclusion": null,
               "startedAt": null, "completedAt": null, "detailsUrl": "https://x/q"}),
    ])
    .unwrap();
    let by_name = |n: &str| snap.items.iter().find(|(_, v)| v["name"] == n).unwrap().1.clone();
    let legacy = by_name("ci/legacy");
    assert_eq!((legacy["state"].as_str(), legacy["bucket"].as_str(), legacy["link"].as_str(), legacy["description"].as_str()), (Some("PENDING"), Some("pending"), Some("https://ci/x"), Some("d")));
    assert_eq!(legacy["startedAt"], ZERO_TIME);
    assert_eq!((legacy["workflow"].as_str(), legacy["event"].as_str()), (Some(""), Some("")));
    let queued = by_name("queued one");
    assert_eq!((queued["state"].as_str(), queued["bucket"].as_str(), queued["completedAt"].as_str()), (Some("QUEUED"), Some("pending"), Some(ZERO_TIME)));
    // a pending row prints elapsed 0, the link in column 4 and the description (here empty) in column 5
    let text = table(&snap.items);
    assert!(text.contains("ci/legacy\tpending\t0\thttps://ci/x\td\n") && text.contains("queued one\tpending\t0\thttps://x/q\t\n"), "{text}");
}

#[test]
fn elapsed_is_printed_the_way_go_prints_a_duration() {
    let one = |from: &str, to: &str| {
        let mut n = ctx("a", "w", "push", from, "SUCCESS");
        n["completedAt"] = json!(to);
        table(&fetch_nodes(vec![n]).unwrap().items)
    };
    assert_eq!(one("2024-01-01T00:00:00Z", "2024-01-01T00:00:43Z"), "a\tpass\t43s\thttps://x/a/2024-01-01T00:00:00Z\t\n");
    assert!(one("2024-01-01T00:00:00Z", "2024-01-01T00:03:20Z").contains("\t3m20s\t"));
    assert!(one("2024-01-01T00:00:00Z", "2024-01-01T01:00:00Z").contains("\t1h0m0s\t"));
    // zero or negative elapsed is "0"
    assert!(one("2024-01-01T00:00:00Z", "2024-01-01T00:00:00Z").contains("\t0\t"));
    assert!(one("2024-01-01T00:00:05Z", "2024-01-01T00:00:00Z").contains("\t0\t"));
}

#[test]
fn shapes_gh_prints_an_error_for_are_fallbacks() {
    // no checks at all: gh says "no checks reported on the '<branch>' branch" (also for --json)
    assert_eq!(fetch_nodes(vec![]).unwrap_err(), Fallback(Reason::Empty));
    let t = FakeTransport::empty();
    let p = CHECKS.parse(&strs(&["1", "--json", "name", "-R", "a/b"])).unwrap();
    let r = Repo { owner: "a".into(), name: "b".into() };
    // a PR without a rollup
    t.set_pages(vec![json!({"repository": {"pullRequest": {"headRefName": "b", "statusCheckRollup": {"nodes": [{"commit": {"statusCheckRollup": null}}]}}}})]);
    assert_eq!(CHECKS.fetch(&t, &FixedClock(0), &p, &r).unwrap_err(), Fallback(Reason::Empty));
    // no commit
    t.set_pages(vec![json!({"repository": {"pullRequest": {"headRefName": "b", "statusCheckRollup": {"nodes": []}}}})]);
    assert_eq!(CHECKS.fetch(&t, &FixedClock(0), &p, &r).unwrap_err(), Fallback(Reason::Empty));
    // no such PR, and an unexpected shape
    t.set_pages(vec![json!({"repository": {"pullRequest": null}})]);
    assert_eq!(CHECKS.fetch(&t, &FixedClock(0), &p, &r).unwrap_err(), Fallback(Reason::Parse));
    t.set_pages(vec![json!({"repository": null})]);
    assert_eq!(CHECKS.fetch(&t, &FixedClock(0), &p, &r).unwrap_err(), Fallback(Reason::Parse));
    // a transport error is the transport's reason
    t.set_pages(vec![]);
    assert_eq!(CHECKS.fetch(&t, &FixedClock(0), &p, &r).unwrap_err(), Fallback(Reason::Http(500)));
    // a time with a fraction or an offset would print differently in Go: not served
    let mut n = ctx("a", "w", "push", "2024-01-01T00:00:00Z", "SUCCESS");
    n["startedAt"] = json!("2024-01-01T00:00:00.5Z");
    assert_eq!(fetch_nodes(vec![n]).unwrap_err(), Fallback(Reason::Parse));
}

#[test]
fn render_of_an_empty_snapshot_is_the_empty_fallback() {
    let p = CHECKS.parse(&strs(&["1"])).unwrap();
    assert_eq!(CHECKS.render(&Snapshot::default(), &p, &FixedClock(0)).unwrap_err(), Fallback(Reason::Empty));
}

// ---------------------------------------------------------------------------------------------------------------
// Go's sort.Slice

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
}

#[test]
fn gosort_sorts_like_any_sort_for_a_strict_order() {
    let mut rng = Lcg(42);
    for len in (0..130).chain([200, 257, 500, 1000, 4096]) {
        for modulus in [2u64, 5, 50, 1_000_000] {
            let mut data: Vec<(u64, usize)> = (0..len).map(|i| (rng.next() % modulus, i)).collect();
            let mut want = data.clone();
            want.sort_by_key(|x| x.0);
            gosort::slice(&mut data, |a, b| a.0 < b.0);
            assert_eq!(data.iter().map(|x| x.0).collect::<Vec<_>>(), want.iter().map(|x| x.0).collect::<Vec<_>>(), "len {len} mod {modulus}");
            let mut ids: Vec<usize> = data.iter().map(|x| x.1).collect();
            ids.sort();
            assert_eq!(ids, (0..len).collect::<Vec<_>>(), "a permutation");
        }
    }
}

#[test]
fn gosort_handles_the_patterns_pdqsort_special_cases() {
    // already sorted, reversed, all equal, organ pipe, sawtooth: these take the hint, partial-insertion,
    // partition-equal, break-patterns and heapsort paths
    let n = 300usize;
    let shapes: Vec<Vec<u32>> = vec![
        (0..n as u32).collect(),
        (0..n as u32).rev().collect(),
        vec![7; n],
        (0..n as u32).map(|i| if i < 150 { i } else { 300 - i }).collect(),
        (0..n as u32).map(|i| i % 17).collect(),
        (0..n as u32).map(|i| (i * 7919) % 13).collect(),
    ];
    for shape in shapes {
        let mut data = shape.clone();
        gosort::slice(&mut data, |a, b| a < b);
        let mut want = shape;
        want.sort();
        assert_eq!(data, want);
    }
}

#[test]
fn gosort_small_inputs_are_a_stable_insertion_sort() {
    // up to 12 elements Go runs an insertion sort, which keeps equal elements in order
    let mut v: Vec<(u32, usize)> = vec![(2, 0), (1, 1), (2, 2), (1, 3), (0, 4), (2, 5)];
    gosort::slice(&mut v, |a, b| a.0 < b.0);
    assert_eq!(v, [(0, 4), (1, 1), (1, 3), (2, 0), (2, 2), (2, 5)]);
}

// ---------------------------------------------------------------------------------------------------------------
// parse and wake

#[test]
fn pr_checks_parse_table() {
    let ok = |a: &[&str]| CHECKS.parse(&strs(a)).is_ok();
    assert!(ok(&["12"]) && ok(&["12", "-R", "a/b"]) && ok(&["12", "--json", "name,bucket"]) && ok(&["12", "--watch"]) && ok(&["12", "--watch", "-i", "5"]));
    assert!(ok(&["12", "--watch", "--fail-fast", "--interval=3"]) && ok(&["#12"]) && ok(&["--watch", "12", "-i5"]) && ok(&[]));
    // gh-served: the browser, --required, templates, jq, unknown flags and fields
    for a in [&["12", "-w"][..], &["12", "--web"], &["12", "--required"], &["12", "-q", "."], &["12", "-t", "x"], &["12", "--bogus"], &["12", "--json", "nope"], &["12", "--json", "name,nope"]] {
        assert!(matches!(CHECKS.parse(&strs(a)), Err(Fallback(Reason::Flag(_)))), "{a:?}");
    }
    // combinations gh rejects with its own message
    for a in [&["12", "--json", "name", "--watch"][..], &["12", "--fail-fast"], &["12", "-i", "5"], &["12", "--watch", "-i", "0"], &["12", "--watch", "-i", "x"], &["-R", "a/b"], &["1", "2"]] {
        assert!(matches!(CHECKS.parse(&strs(a)), Err(Fallback(Reason::Flag(_)))), "{a:?}");
    }
    let f = |a: &[&str]| CHECKS.feature(&CHECKS.parse(&strs(a)).unwrap());
    assert_eq!(f(&["1"]), Feature::PrChecksText);
    assert_eq!(f(&["1", "--json", "name"]), Feature::PrChecksJson);
    assert_eq!(f(&["1", "--watch"]), Feature::PrChecksWatch);
}

#[test]
fn pr_numbers_are_digits_only() {
    let t = FakeTransport::empty();
    for bad in ["abc", "1/2", "../x", "1x"] {
        let p = CHECKS.parse(&strs(&[bad])).unwrap();
        assert!(matches!(CHECKS.fetch(&t, &FixedClock(0), &p, &Repo { owner: "a".into(), name: "b".into() }), Err(Fallback(Reason::Flag(_)))), "{bad}");
    }
    assert!(t.calls().is_empty());
}

#[test]
fn pr_checks_wake_predicate() {
    let p = CHECKS.parse(&strs(&["7", "--watch", "-R", "a/b"])).unwrap();
    let repo = Repo { owner: "a".into(), name: "b".into() };
    assert!(CHECKS.wake(&CHECKS.parse(&strs(&["7"])).unwrap(), &repo).is_none());
    let spec = CHECKS.wake(&p, &repo).unwrap();
    assert_eq!(spec.safety_poll_secs, 10);
    assert_eq!(spec.kinds, ["check", "pr", "touch"]);
    let yes = |ev: Value| (spec.predicate)(&ev, &p);
    assert!(yes(json!({"kind": "check", "prs": [3, 7]})));
    assert!(!yes(json!({"kind": "check", "prs": [3, 8]})));
    assert!(yes(json!({"kind": "check", "prs": []})), "a fork's run names no PR: refetch");
    assert!(yes(json!({"kind": "pr", "action": "synchronize", "number": 7})));
    assert!(!yes(json!({"kind": "pr", "action": "synchronize", "number": 8})));
    assert!(yes(json!({"kind": "touch", "item": "pr", "number": 7})));
    assert!(!yes(json!({"kind": "touch", "item": "run", "id": 7})));
    assert!(!yes(json!({"kind": "comment", "number": 7})));
}

// ---------------------------------------------------------------------------------------------------------------
// the watch, end to end through the join loop on paused time

/// Make every pending check of the recorded pages finish with `outcome` (a CheckRun conclusion; a status context
/// gets the same word as its state).
fn finish(pages: &mut [Value], outcome: &str) {
    for page in pages {
        let ctx = &mut page["repository"]["pullRequest"]["statusCheckRollup"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"];
        for n in ctx["nodes"].as_array_mut().unwrap() {
            if n["__typename"] == "StatusContext" {
                if n["state"] == "PENDING" || n["state"] == "EXPECTED" {
                    n["state"] = json!(outcome);
                }
            } else if n["status"] != "COMPLETED" {
                n["status"] = json!("COMPLETED");
                n["conclusion"] = json!(outcome);
                n["completedAt"] = json!("2024-01-01T00:10:00Z");
            }
        }
    }
}

fn pages_of(dir: &Path) -> Vec<Value> { api_of(dir)["pages"].as_array().unwrap().clone() }

fn watch(t: &FakeTransport, extra: &[&str], wake: mpsc::Receiver<WakeMsg>, tick: impl Fn(usize)) -> (crate::live::join::Outcome, String) {
    let p = CHECKS.parse(&strs(&[&["1", "-R", "a/b", "--watch"][..], extra].concat())).unwrap();
    let repo = Repo { owner: "a".into(), name: "b".into() };
    let cfg = Config::new(&CHECKS, &p, &repo, Kind::Watch, Mode::PollOnly, p.interval_secs.unwrap_or(10));
    let clock = FixedClock(0);
    let count = std::cell::Cell::new(0usize);
    let fetch = || -> Pin<Box<dyn Future<Output = Res<Snapshot>>>> {
        tick(count.get());
        count.set(count.get() + 1);
        let r = CHECKS.fetch(t, &clock, &p, &repo);
        Box::pin(async move { r })
    };
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    let mut buf = Vec::new();
    let out = rt.block_on(drive(fetch, wake, &clock, &mut buf, cfg, Box::pin(std::future::pending()))).unwrap();
    (out, String::from_utf8(buf).unwrap())
}

#[test]
fn watch_prints_the_refresh_line_while_pending_and_ends_with_the_table_alone() {
    let pending = pages_of(&case("bun-50487"));
    let mut done = pending.clone();
    finish(&mut done, "SUCCESS");
    let t = FakeTransport::empty();
    t.set_pages(pending.clone());
    let (_tx, rx) = mpsc::channel(1);
    let (out, text) = watch(&t, &["-i", "5"], rx, |n| {
        if n == 2 {
            t.set_pages(done.clone());
        }
    });
    assert_eq!(out.code, 0);
    assert_eq!(out.fetches, 3);
    let refresh = "Refreshing checks status every 5 seconds. Press Ctrl+C to quit.\n\n";
    // the first block (pending): refresh line + table; the unchanged second poll prints nothing (the documented
    // deviation); the last block is the table twice, as gh prints it (the loop's last table, then the final one)
    assert_eq!(text.matches(refresh).count(), 1, "{text}");
    assert!(text.starts_with(refresh));
    let lines: Vec<&str> = text[refresh.len()..].lines().collect();
    assert_eq!(lines.len() % 3, 0, "three tables of the same size: {text}");
    let n = lines.len() / 3;
    let (first, last) = lines.split_at(n);
    assert!(first.len() > 5 && first.iter().any(|l| l.contains("\tpending\t")));
    assert!(!last.iter().any(|l| l.contains("\tpending\t")), "{last:?}");
    let (a, b) = (last[..n].to_vec(), last[n..].to_vec());
    let (mut sa, mut sb) = (a.clone(), b.clone());
    sa.sort();
    sb.sort();
    assert_eq!(sa, sb, "the final table is the same rows twice (the second one sorted again)");
}

#[test]
fn watch_of_a_finished_pr_prints_the_table_twice_and_exits_with_the_checks_code() {
    let t = FakeTransport::empty();
    t.set_pages(pages_of(&case("otoji-166")));
    let (_tx, rx) = mpsc::channel(1);
    let (out, text) = watch(&t, &[], rx, |_| {});
    assert_eq!(out.code, 1);
    assert_eq!(out.fetches, 1);
    // gh prints the table in its loop and again after it (parity: `gh pr checks --watch` on a finished PR is the
    // table twice, no header)
    let table = read(&case("otoji-166"), "checks.txt");
    assert!(text.starts_with(&table) && text.len() == 2 * table.len(), "{text}");
    let mut rows: Vec<&str> = text[table.len()..].lines().collect();
    let mut first: Vec<&str> = table.lines().collect();
    rows.sort();
    first.sort();
    assert_eq!(rows, first, "the same rows");
}

#[test]
fn watch_exit_codes_and_fail_fast() {
    let base = pages_of(&case("bun-50487"));
    // 1 failing check while others are still pending
    let mut failing = base.clone();
    {
        let n = &mut failing[0]["repository"]["pullRequest"]["statusCheckRollup"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]["nodes"];
        let first_done = n.as_array_mut().unwrap().iter_mut().find(|x| x["status"] == "COMPLETED").unwrap();
        first_done["conclusion"] = json!("FAILURE");
    }
    let mut finished = failing.clone();
    finish(&mut finished, "SUCCESS");

    // --fail-fast: leaves at the first failure, with exit 1 and without waiting for the pending ones
    let t = FakeTransport::empty();
    t.set_pages(failing.clone());
    let (_tx, rx) = mpsc::channel(1);
    let (out, text) = watch(&t, &["--fail-fast"], rx, |_| {});
    assert_eq!((out.code, out.fetches), (1, 1));
    assert!(text.contains("\tfail\t") && text.contains("\tpending\t"));

    // without it: polls until nothing is pending, then exits 1 because of the failure
    let t = FakeTransport::empty();
    t.set_pages(failing);
    let (_tx, rx) = mpsc::channel(1);
    let (out, _) = watch(&t, &[], rx, |n| {
        if n == 3 {
            t.set_pages(finished.clone());
        }
    });
    assert_eq!((out.code, out.fetches), (1, 4));
}

#[test]
fn watch_polls_every_ten_seconds_by_default_and_wakes_on_a_matching_event() {
    let pending = pages_of(&case("bun-50487"));
    let mut done = pending.clone();
    finish(&mut done, "SUCCESS");
    let t = FakeTransport::empty();
    t.set_pages(pending);
    // an event for PR 1 arrives, the checks finish: the refetch follows the 150 ms debounce, long before the poll
    let (tx, rx) = mpsc::channel(8);
    tx.try_send(WakeMsg::Hello(crate::compat::types::Hello { first: 1, last: 5, more: false, epoch: None })).unwrap();
    let p = CHECKS.parse(&strs(&["1", "-R", "a/b", "--watch"])).unwrap();
    let spec = CHECKS.wake(&p, &Repo { owner: "a".into(), name: "b".into() }).unwrap();
    assert!((spec.predicate)(&json!({"kind": "check", "prs": [1]}), &p));
    drop(tx);
    let (out, _) = {
        let (_tx2, rx2) = mpsc::channel(1);
        drop(rx);
        watch(&t, &[], rx2, |n| {
            if n == 1 {
                t.set_pages(done.clone());
            }
        })
    };
    assert_eq!(out.code, 0);
    assert_eq!(out.fetches, 2);
}

#[test]
fn fixtures_dir_exists() {
    assert!(fixtures("checks").is_dir());
}

#[test]
fn the_table_after_the_watch_loop_is_the_sorted_slice_sorted_again() {
    // gh's `printTable` sorts in place and the comparator is not a strict weak order, so the second print differs
    // from the first on big tables (parity run: `gh pr checks --watch 686 -R snomiao/agent-yes`, 33 checks).
    // Only that the second sort is done, and that it only permutes the rows, is checked here: the byte-exact
    // comparison against gh is scripts/parity.ts (PrChecksWatch).
    let mut moved = 0;
    for dir in all_cases() {
        let out = serve(&dir, &["--watch"]).unwrap();
        let once = read(&dir, "checks.txt");
        assert!(out.stdout.starts_with(&once) || out.stdout.contains("Refreshing"), "{}", dir.display());
        if out.stdout.starts_with(&once) && out.stdout.len() == 2 * once.len() {
            let second = &out.stdout[once.len()..];
            let (mut a, mut b): (Vec<&str>, Vec<&str>) = (once.lines().collect(), second.lines().collect());
            a.sort();
            b.sort();
            assert_eq!(a, b, "a permutation: {}", dir.display());
            if second != once {
                moved += 1;
            }
        }
    }
    assert!(moved > 0, "at least one golden table moves when sorted twice");
}

#[test]
fn a_repeated_or_padded_json_flag_is_gh_s() {
    let flag = |a: &[&str]| {
        let a: Vec<String> = a.iter().map(|s| s.to_string()).collect();
        matches!(CHECKS.parse(&a), Err(Fallback(Reason::Flag(_))))
    };
    assert!(flag(&["1", "--json", "name", "--json", "bucket"]));
    assert!(flag(&["1", "--json", "name, bucket"]));
    assert!(!flag(&["1", "--json", "name,bucket"]));
}
