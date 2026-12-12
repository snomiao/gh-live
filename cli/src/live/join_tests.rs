//! Tests for the join loop (spec 7.4). Everything runs on tokio's paused clock with a scripted wake channel, a
//! `FakeTransport` over a `World` and a fixed clock: nothing touches the network or the real time.

use super::*;
use crate::compat::types::{Command, FollowOpts, Parsed, Repo, Row};
use crate::live::diff::diff_rows;
use crate::render::time::FixedClock;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::time::sleep;

// ----- fakes -----

#[derive(Default)]
struct World {
    items: Mutex<Vec<Value>>,
    failures: Mutex<VecDeque<u16>>,
    fetches: AtomicUsize,
}

impl World {
    fn new(items: Vec<Value>) -> Arc<World> {
        Arc::new(World { items: Mutex::new(items), ..Default::default() })
    }
    fn set(&self, items: Vec<Value>) {
        *self.items.lock().unwrap() = items;
    }
    fn fail_next(&self, codes: &[u16]) {
        self.failures.lock().unwrap().extend(codes.iter().copied());
    }
    fn fetches(&self) -> usize {
        self.fetches.load(Ordering::SeqCst)
    }
}

struct FakeTransport(Arc<World>);

impl Transport for FakeTransport {
    fn graphql(&self, _q: &str, _v: &Value) -> Res<Value> {
        self.0.fetches.fetch_add(1, Ordering::SeqCst);
        if let Some(code) = self.0.failures.lock().unwrap().pop_front() {
            return Err(Fallback(Reason::Http(code)));
        }
        Ok(Value::Array(self.0.items.lock().unwrap().clone()))
    }
    fn rest(&self, _p: &str, _e: Option<&str>) -> Res<crate::compat::types::RestResp> {
        Err(Fallback(Reason::Parse))
    }
    fn rest_paged(&self, _p: &str, _m: usize) -> Res<Vec<Value>> {
        Err(Fallback(Reason::Parse))
    }
}

fn item(id: &str, t: &str) -> Value {
    json!({ "id": id, "t": t, "pending": false, "updatedAt": "2024-01-01T00:00:00Z" })
}

fn pending(id: &str, t: &str) -> Value {
    json!({ "id": id, "t": t, "pending": true, "updatedAt": "2024-01-01T00:00:00Z" })
}

fn rows_of(s: &Snapshot) -> Vec<(Key, Row)> {
    s.items
        .iter()
        .map(|(k, v)| (k.clone(), Row { text: format!("{}\t{}", v["id"].as_str().unwrap(), v["t"].as_str().unwrap()), json: v.clone() }))
        .collect()
}

/// Items are `{id, t, pending, fail?}`. Follow renders `id TAB t` rows; Watch renders one `block` line and exits
/// with 1 for a failed item, 8 while something is pending, else 0.
struct FakeCmd;

impl Command for FakeCmd {
    fn feature(&self, _p: &Parsed) -> crate::compat::types::Feature {
        crate::compat::types::Feature::PrListText
    }
    fn parse(&self, _argv: &[String]) -> Res<Parsed> {
        Err(Fallback(Reason::Parse))
    }
    fn fetch(&self, t: &dyn Transport, c: &dyn Clock, _p: &Parsed, _r: &Repo) -> Res<Snapshot> {
        let v = t.graphql("", &Value::Null)?;
        let items = v
            .as_array()
            .ok_or(Fallback(Reason::Parse))?
            .iter()
            .map(|i| (Key(i["id"].as_str().unwrap().to_string()), i.clone()))
            .collect();
        Ok(Snapshot { items, fetched_ms: c.now_ms() })
    }
    fn render(&self, s: &Snapshot, p: &Parsed, _c: &dyn Clock) -> Res<Out> {
        if p.watch {
            let body: Vec<String> = s.items.iter().map(|(k, v)| format!("{}:{}:{}", k.0, v["t"].as_str().unwrap(), v["pending"])).collect();
            let failed = s.items.iter().any(|(_, v)| v["fail"] == true);
            let code = if failed { 1 } else if self.is_pending(s) { 8 } else { 0 };
            return Ok(Out { stdout: format!("block {}\n", body.join(" ")), stderr: String::new(), code });
        }
        if s.items.is_empty() {
            return Err(Fallback(Reason::Empty));
        }
        Ok(Out { stdout: rows_of(s).iter().map(|(_, r)| format!("{}\n", r.text)).collect(), stderr: String::new(), code: 0 })
    }
    fn wake(&self, _p: &Parsed, _r: &Repo) -> Option<WakeSpec> {
        fn predicate(ev: &Value, _p: &Parsed) -> bool {
            ev.get("ignore").is_none()
        }
        Some(WakeSpec { kinds: &["pr", "touch"], predicate, safety_poll_secs: 60 })
    }
    fn diff(&self, prev: &Snapshot, next: &Snapshot, _p: &Parsed) -> Vec<Change> {
        diff_rows(&rows_of(prev), &rows_of(next))
    }
    fn is_pending(&self, s: &Snapshot) -> bool {
        s.items.iter().any(|(_, v)| v["pending"] == true)
    }
}

// ----- harness -----

#[derive(Clone)]
struct Opts {
    kind: Kind,
    mode: Mode,
    poll: u64,
    timeout: Option<u64>,
    count: Option<usize>,
    json: bool,
    fail_fast: bool,
    interrupt_after: Option<u64>,
}

impl Opts {
    /// A follow that ends by itself after `timeout` seconds (exit 124).
    fn follow(poll: u64, timeout: u64) -> Opts {
        Opts { kind: Kind::Follow, mode: Mode::Stream, poll, timeout: Some(timeout), count: None, json: false, fail_fast: false, interrupt_after: None }
    }
    fn watch(poll: u64) -> Opts {
        Opts { kind: Kind::Watch, timeout: None, ..Opts::follow(poll, 0) }
    }
    fn parsed(&self) -> Parsed {
        Parsed {
            follow: (self.kind == Kind::Follow).then_some(FollowOpts { timeout_secs: self.timeout, count: self.count }),
            watch: self.kind == Kind::Watch,
            json: self.json.then(|| vec!["id".to_string()]),
            fail_fast: self.fail_fast,
            ..Default::default()
        }
    }
}

struct Done {
    result: Res<Outcome>,
    out: String,
}

impl Done {
    fn code(&self) -> i32 {
        self.result.as_ref().unwrap().code
    }
    fn outcome(&self) -> &Outcome {
        self.result.as_ref().unwrap()
    }
}

fn repo() -> Repo {
    Repo { owner: "owner".into(), name: "repo".into() }
}

/// Run `drive` on the current (paused) runtime with `script` feeding the wake channel from a task of its own.
async fn go<Fut>(world: &Arc<World>, o: &Opts, tweak: impl FnOnce(&mut Config), script: impl FnOnce(mpsc::Sender<WakeMsg>, Arc<World>) -> Fut) -> Done
where
    Fut: Future<Output = ()> + Send + 'static,
{
    go_full(world, o, tweak, 0, no_rate, script).await
}

/// `go`, with every fetch taking `fetch_ms` of (paused) time and a source for the rate-limit headers.
async fn go_full<Fut>(
    world: &Arc<World>,
    o: &Opts,
    tweak: impl FnOnce(&mut Config),
    fetch_ms: u64,
    rate: fn() -> RateInfo,
    script: impl FnOnce(mpsc::Sender<WakeMsg>, Arc<World>) -> Fut,
) -> Done
where
    Fut: Future<Output = ()> + Send + 'static,
{
    let (tx, rx) = mpsc::channel(256);
    tokio::spawn(script(tx, world.clone()));
    let (parsed, repo) = (o.parsed(), repo());
    let mut cfg = Config::new(&FakeCmd, &parsed, &repo, o.kind, o.mode, o.poll);
    tweak(&mut cfg);
    let (t, clock) = (FakeTransport(world.clone()), FixedClock(0));
    let (p2, r2) = (parsed.clone(), repo.clone());
    let fetch = move || -> FetchFut {
        let r = FakeCmd.fetch(&t, &clock, &p2, &r2);
        Box::pin(async move {
            if fetch_ms > 0 { ms(fetch_ms).await; }
            r
        })
    };
    let interrupt: Pin<Box<dyn Future<Output = ()>>> = match o.interrupt_after {
        Some(s) => Box::pin(sleep(Duration::from_secs(s))),
        None => Box::pin(std::future::pending()),
    };
    let mut buf = Vec::new();
    let result = drive_with(fetch, rx, &FixedClock(0), &mut buf, cfg, interrupt, rate).await;
    Done { result, out: String::from_utf8(buf).unwrap() }
}

fn hello(first: u64, last: u64) -> WakeMsg {
    WakeMsg::Hello(Hello { first, last, more: false, epoch: None })
}

fn hello_e(first: u64, last: u64, more: bool, epoch: &str) -> WakeMsg {
    WakeMsg::Hello(Hello { first, last, more, epoch: Some(epoch.into()) })
}

fn ev(seq: u64) -> WakeMsg {
    WakeMsg::Event { seq, ev: json!({ "repo": "Owner/Repo", "kind": "pr", "action": "opened", "number": 1 }) }
}

/// An event that moves the cursor but never wakes a refetch.
fn quiet(seq: u64) -> WakeMsg {
    WakeMsg::Event { seq, ev: json!({ "repo": "owner/repo", "kind": "pr", "ignore": true }) }
}

async fn ms(n: u64) {
    sleep(Duration::from_millis(n)).await;
}

// ----- 7.4 cases -----

#[tokio::test(start_paused = true)]
async fn case1_hello_snapshot_event_diff() {
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(60, 10), |_| {}, |tx, w| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(1000).await;
        w.set(vec![item("1", "a"), item("2", "b")]);
        tx.send(ev(11)).await.unwrap();
        ms(60_000).await;
    })
    .await;
    assert_eq!(d.code(), 124);
    assert_eq!(d.out, "1\ta\n+\t2\tb\n");
    assert_eq!(d.outcome().fetches, 2);
    assert_eq!(d.outcome().cursor_log, [10, 11]);
}

#[tokio::test(start_paused = true)]
async fn case2_event_already_reflected_in_the_snapshot_prints_nothing_extra() {
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(60, 10), |_| {}, |tx, _| async move {
        tx.send(hello(1, 10)).await.unwrap();
        tx.send(ev(11)).await.unwrap(); // arrives with the snapshot, which already has the change
        ms(60_000).await;
    })
    .await;
    assert_eq!(d.out, "1\ta\n");
    // snapshot + the event's refetch + the two settling retries, all with an empty diff
    assert_eq!(d.outcome().fetches, 4);
}

#[tokio::test(start_paused = true)]
async fn case3_same_seq_twice_is_one_refetch() {
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(60, 10), |_| {}, |tx, w| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(500).await;
        w.set(vec![item("1", "a"), item("2", "b")]);
        for _ in 0..3 {
            tx.send(ev(11)).await.unwrap();
        }
        ms(60_000).await;
    })
    .await;
    assert_eq!(d.out, "1\ta\n+\t2\tb\n");
    assert_eq!(d.outcome().fetches, 2);
}

#[tokio::test(start_paused = true)]
async fn case3c_a_duplicate_seq_beyond_the_debounce_window_is_not_a_refetch() {
    // Spaced a second apart, the 150 ms debounce cannot coalesce them: only the seq <= cursor dedupe can.
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(600, 20), |_| {}, |tx, w| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(500).await;
        w.set(vec![item("1", "a"), item("2", "b")]);
        for _ in 0..3 {
            tx.send(ev(11)).await.unwrap();
            ms(1000).await;
        }
        ms(60_000).await;
    })
    .await;
    assert_eq!(d.out, "1\ta\n+\t2\tb\n");
    assert_eq!(d.outcome().fetches, 2);
}

#[tokio::test(start_paused = true)]
async fn case3b_other_repos_and_kinds_do_not_wake() {
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(60, 10), |_| {}, |tx, _| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(500).await;
        tx.send(WakeMsg::Event { seq: 11, ev: json!({ "repo": "other/repo", "kind": "pr" }) }).await.unwrap();
        tx.send(WakeMsg::Event { seq: 12, ev: json!({ "repo": "owner/repo", "kind": "push" }) }).await.unwrap();
        tx.send(quiet(13)).await.unwrap();
        ms(60_000).await;
    })
    .await;
    assert_eq!(d.outcome().fetches, 1);
    assert_eq!(d.outcome().cursor_log, [10, 11, 12, 13]);
}

#[tokio::test(start_paused = true)]
async fn case4_gap_on_reconnect_is_one_refetch() {
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(600, 20), |_| {}, |tx, w| async move {
        tx.send(hello(1, 10)).await.unwrap();
        tx.send(quiet(11)).await.unwrap();
        ms(1000).await;
        tx.send(WakeMsg::Closed).await.unwrap();
        w.set(vec![item("1", "a"), item("2", "b")]);
        tx.send(hello(20, 25)).await.unwrap(); // 12..19 were dropped
        ms(60_000).await;
    })
    .await;
    assert_eq!(d.out, "1\ta\n+\t2\tb\n");
    assert_eq!(d.outcome().fetches, 2);
    assert_eq!(d.outcome().cursor_log, [10, 11, 25]);
}

#[tokio::test(start_paused = true)]
async fn case4b_no_gap_no_refetch() {
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(600, 20), |_| {}, |tx, _| async move {
        tx.send(hello(1, 10)).await.unwrap();
        tx.send(quiet(11)).await.unwrap();
        ms(1000).await;
        tx.send(WakeMsg::Closed).await.unwrap();
        tx.send(hello(12, 14)).await.unwrap(); // the replay starts right after our cursor
        ms(60_000).await;
    })
    .await;
    assert_eq!(d.outcome().fetches, 1);
    assert_eq!(d.outcome().cursor_log, [10, 11, 14]);
}

#[tokio::test(start_paused = true)]
async fn case5_reset_moves_the_cursor_back_and_refetches_once() {
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(600, 20), |_| {}, |tx, w| async move {
        tx.send(hello(1, 50)).await.unwrap();
        ms(1000).await;
        tx.send(WakeMsg::Closed).await.unwrap();
        w.set(vec![item("1", "a"), item("2", "b")]);
        tx.send(hello(1, 3)).await.unwrap(); // last < cursor: the log was reset
        ms(500).await;
        tx.send(quiet(4)).await.unwrap(); // seq 4 is new in the reset log and is not deduped against 50
        ms(60_000).await;
    })
    .await;
    assert_eq!(d.out, "1\ta\n+\t2\tb\n");
    assert_eq!(d.outcome().fetches, 2);
    assert_eq!(d.outcome().cursor_log, [50, 3, 4]);
}

#[tokio::test(start_paused = true)]
async fn case6_epoch_change_with_a_higher_last_refetches() {
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(600, 20), |_| {}, |tx, w| async move {
        tx.send(hello_e(1, 10, false, "A")).await.unwrap();
        ms(1000).await;
        tx.send(WakeMsg::Closed).await.unwrap();
        w.set(vec![item("1", "a"), item("2", "b")]);
        tx.send(hello_e(5, 100, false, "B")).await.unwrap(); // regrown past our cursor: last < cursor cannot see it
        ms(60_000).await;
    })
    .await;
    assert_eq!(d.out, "1\ta\n+\t2\tb\n");
    assert_eq!(d.outcome().fetches, 2);
    assert_eq!(d.outcome().cursor_log, [10, 100]);

    // the same hellos without an epoch look like a normal reconnect: no refetch
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(600, 20), |_| {}, |tx, _| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(1000).await;
        tx.send(WakeMsg::Closed).await.unwrap();
        tx.send(hello(5, 100)).await.unwrap();
        ms(60_000).await;
    })
    .await;
    assert_eq!(d.outcome().fetches, 1);
}

#[tokio::test(start_paused = true)]
async fn case7_more_pages_move_the_cursor_only_at_the_last_one() {
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(600, 20), |_| {}, |tx, _| async move {
        tx.send(hello_e(1, 10, false, "A")).await.unwrap();
        ms(1000).await;
        tx.send(WakeMsg::Closed).await.unwrap();
        for (page, last_seq) in [(1, 12u64), (2, 14), (3, 16)] {
            for s in (last_seq - 1)..=last_seq {
                tx.send(quiet(s)).await.unwrap();
            }
            let more = page < 3;
            tx.send(hello_e(1, 100, more, "A")).await.unwrap();
            ms(100).await;
        }
        ms(60_000).await;
    })
    .await;
    // events move the cursor one by one; hello.last (100) is taken only after the third page
    assert_eq!(d.outcome().cursor_log, [10, 11, 12, 13, 14, 15, 16, 100]);
    assert_eq!(d.outcome().fetches, 1);
}

#[tokio::test(start_paused = true)]
async fn case8_replica_lag_is_caught_by_the_settling_retry() {
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(600, 20), |_| {}, |tx, w| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(1000).await;
        tx.send(ev(11)).await.unwrap(); // GitHub does not show the change yet
        ms(1500).await; // t = 2.5 s; the retry is due at about 3.15 s
        w.set(vec![item("1", "a"), item("2", "b")]);
        ms(60_000).await;
    })
    .await;
    assert_eq!(d.out, "1\ta\n+\t2\tb\n");
    assert_eq!(d.outcome().fetches, 3); // snapshot, the event's refetch, the first retry (which saw it)
}

#[tokio::test(start_paused = true)]
async fn case8b_a_new_event_restarts_the_settling_sequence() {
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(600, 30), |_| {}, |tx, _| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(1000).await;
        tx.send(ev(11)).await.unwrap(); // refetch at 1.15 s, retries due at 3.15 s and 5.15 s
        ms(1000).await;
        tx.send(ev(12)).await.unwrap(); // t = 2.0 s: cancels them; refetch at 2.15 s, retries at 4.15 s and 6.15 s
        ms(60_000).await;
    })
    .await;
    // snapshot, 2 event refetches, 2 retries of the second sequence (none of the first one)
    assert_eq!(d.outcome().fetches, 5);
}

#[tokio::test(start_paused = true)]
async fn case8c_an_item_older_than_the_event_counts_as_behind() {
    let at = |s: &str| json!({ "id": "1", "t": s, "pending": false, "updatedAt": if s == "c" { "2024-01-01T00:00:10Z" } else { "2024-01-01T00:00:05Z" } });
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(600, 30), |_| {}, |tx, w| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(1000).await;
        w.set(vec![at("b")]); // a change, but older than the event
        tx.send(WakeMsg::Event {
            seq: 11,
            ev: json!({ "repo": "owner/repo", "kind": "touch", "number": 1, "updated_at": "2024-01-01T00:00:10Z" }),
        })
        .await
        .unwrap();
        ms(1500).await;
        w.set(vec![at("c")]); // now it has caught up
        ms(60_000).await;
    })
    .await;
    assert_eq!(d.out, "1\ta\n~\t1\tb\n~\t1\tc\n");
    assert_eq!(d.outcome().fetches, 3);
}

#[tokio::test(start_paused = true)]
async fn case9_no_event_and_no_change_prints_nothing() {
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(5, 21), |_| {}, |tx, _| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(60_000).await;
    })
    .await;
    assert_eq!(d.out, "1\ta\n");
    assert_eq!(d.outcome().fetches, 5); // snapshot + polls at 5, 10, 15, 20 s
}

#[tokio::test(start_paused = true)]
async fn case10_hub_unreachable_at_start_warns_once_and_polls_then_recovers() {
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(2, 30), |_| {}, |tx, w| async move {
        // no hello at all for 6 s: the join degrades after 1.5 s and takes its snapshot
        ms(2000).await;
        w.set(vec![item("1", "a"), item("2", "b")]);
        ms(4000).await;
        tx.send(hello(1, 10)).await.unwrap(); // the stream recovers
        ms(1000).await;
        w.set(vec![item("1", "a"), item("2", "b"), item("3", "c")]);
        tx.send(ev(11)).await.unwrap();
        ms(60_000).await;
    })
    .await;
    assert!(d.outcome().degraded);
    assert_eq!(d.out, "1\ta\n+\t2\tb\n+\t3\tc\n");
    assert_eq!(d.outcome().cursor_log, [10, 11]);
    // the late hello and the event were served promptly, not at the next 2 s poll: allow only the expected fetches
    assert!(d.outcome().fetches < 20, "{}", d.outcome().fetches);
}

#[tokio::test(start_paused = true)]
async fn case10b_a_closed_channel_and_an_early_close_degrade_to_polling() {
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(2, 5), |_| {}, |tx, w| async move {
        drop(tx); // the skeleton's spawn_stream: already closed
        ms(1000).await;
        w.set(vec![item("1", "a"), item("2", "b")]);
    })
    .await;
    assert!(d.outcome().degraded);
    assert_eq!(d.out, "1\ta\n+\t2\tb\n");

    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(2, 5), |_| {}, |tx, _| async move {
        tx.send(WakeMsg::Closed).await.unwrap();
        ms(60_000).await;
    })
    .await;
    assert!(d.outcome().degraded);
}

#[tokio::test(start_paused = true)]
async fn case10c_poll_only_never_reads_the_wake_channel() {
    let world = World::new(vec![item("1", "a")]);
    let mut o = Opts::follow(3, 10);
    o.mode = Mode::PollOnly;
    let d = go(&world, &o, |_| {}, |tx, w| async move {
        let _ = tx.send(hello(1, 10)).await;
        let _ = tx.send(ev(11)).await;
        ms(1000).await;
        w.set(vec![item("1", "a"), item("2", "b")]);
        ms(60_000).await;
    })
    .await;
    assert!(!d.outcome().degraded); // by design, so no warning
    assert_eq!(d.out, "1\ta\n+\t2\tb\n");
    assert_eq!(d.outcome().cursor_log, Vec::<u64>::new());
}

#[tokio::test(start_paused = true)]
async fn case11_a_non_evented_change_is_caught_by_the_poll() {
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(10, 25), |_| {}, |tx, w| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(7000).await;
        w.set(vec![item("1", "edited")]);
        ms(60_000).await;
    })
    .await;
    assert_eq!(d.out, "1\ta\n~\t1\tedited\n");
}

#[tokio::test(start_paused = true)]
async fn case12_pending_items_poll_every_10_seconds_until_terminal() {
    let world = World::new(vec![pending("1", "a")]);
    let d = go(&world, &Opts::follow(60, 35), |_| {}, |tx, w| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(12_000).await;
        w.set(vec![item("1", "a")]); // finished at 12 s, noticed by the poll at 20 s
        ms(60_000).await;
    })
    .await;
    assert_eq!(d.out, "1\ta\n~\t1\ta\n");
    // snapshot + polls at 10 and 20 s; after 20 s nothing is pending, so the 60 s interval applies again
    assert_eq!(d.outcome().fetches, 3);
}

#[tokio::test(start_paused = true)]
async fn case13_rate_limit_waits_and_warns_then_continues() {
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(600, 200), |_| {}, |tx, w| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(500).await;
        w.fail_next(&[429]);
        w.set(vec![item("1", "a"), item("2", "b")]);
        tx.send(ev(11)).await.unwrap();
        ms(300_000).await;
    })
    .await;
    assert!(d.outcome().rate_limited);
    assert_eq!(d.out, "1\ta\n+\t2\tb\n");
    assert_eq!(d.outcome().fetches, 3); // snapshot, the 429, the retry after the wait
}

fn rate_wait_7() -> RateInfo { RateInfo { remaining: 0, retry_after: 7 } }

fn rate_quota_left() -> RateInfo { RateInfo { remaining: 100, retry_after: 0 } }

#[tokio::test(start_paused = true)]
async fn case13d_events_do_not_cut_a_rate_limit_pause_short() {
    // 429 on every call from t=0.5 s, and an event every second for 28 s: the single pause (60 s) must hold, so
    // there are two fetches (snapshot, the 429), not one per event.
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(600, 40), |_| {}, |tx, w| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(500).await;
        w.fail_next(&[429; 200]);
        for seq in 11..40 {
            tx.send(ev(seq)).await.unwrap();
            ms(1000).await;
        }
        ms(60_000).await;
    })
    .await;
    assert!(d.outcome().rate_limited);
    assert_eq!(d.code(), 124);
    assert_eq!(d.outcome().fetches, 2, "snapshot and one 429; the events must not retry during the pause");
}

#[tokio::test(start_paused = true)]
async fn case13e_a_busy_hub_does_not_burn_through_the_failure_budget() {
    // Four 502s in a row, with an event every 300 ms: the backoff (1, 2, 4, 8 s) holds, so the watch survives
    // (five failures in a row would end it) and prints the change after the fifth try.
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(600, 30), |_| {}, |tx, w| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(500).await;
        w.fail_next(&[502; 4]);
        w.set(vec![item("1", "a"), item("2", "b")]);
        for seq in 11..20 {
            tx.send(ev(seq)).await.unwrap();
            ms(300).await;
        }
        ms(60_000).await;
    })
    .await;
    assert_eq!(d.code(), 124);
    assert_eq!(d.out, "1\ta\n+\t2\tb\n");
    assert_eq!(d.outcome().fetches, 6, "snapshot, four failures, one success");
}

#[tokio::test(start_paused = true)]
async fn case13f_retry_after_sets_the_pause() {
    let run = |timeout: u64| async move {
        let world = World::new(vec![item("1", "a")]);
        go_full(&world, &Opts::follow(600, timeout), |_| {}, 0, rate_wait_7, |tx, w| async move {
            tx.send(hello(1, 10)).await.unwrap();
            ms(500).await;
            w.fail_next(&[429]);
            w.set(vec![item("1", "a"), item("2", "b")]);
            tx.send(ev(11)).await.unwrap();
            ms(60_000).await;
        })
        .await
    };
    // The 429 comes at about 0.65 s; `retry-after: 7` means the retry at about 7.65 s, not at 60 s.
    assert_eq!(run(5).await.outcome().fetches, 2);
    let d = run(10).await;
    assert_eq!(d.outcome().fetches, 3);
    assert_eq!(d.out, "1\ta\n+\t2\tb\n");
}

#[tokio::test(start_paused = true)]
async fn case13g_a_403_with_quota_left_is_given_up_sooner_than_a_rate_limit() {
    let forever = |reason: u16, rate: fn() -> RateInfo| async move {
        let world = World::new(vec![item("1", "a")]);
        go_full(&world, &Opts::follow(600, 3000), |_| {}, 0, rate, move |tx, w| async move {
            tx.send(hello(1, 10)).await.unwrap();
            ms(500).await;
            w.fail_next(&vec![reason; 200]);
            tx.send(ev(11)).await.unwrap();
            ms(3_000_000).await;
        })
        .await
    };
    // quota left and no retry-after: not likely a rate limit, so ten minutes of waiting and then exit 1
    let d = forever(403, rate_quota_left).await;
    assert_eq!(d.code(), 1);
    assert_eq!(d.outcome().fetches, 1 + 11);
    // a 429 is always a rate limit
    let d = forever(429, rate_quota_left).await;
    assert_eq!(d.code(), 124);
}

#[tokio::test(start_paused = true)]
async fn case16_a_hello_that_is_already_queued_is_read_after_a_slow_early_fetch() {
    // The early (pre-subscribe) fetch of a watch takes 1.8 s, longer than the 1.5 s hello wait. The hello is
    // waiting in the channel: it must be read, with no "hub unavailable" warning, every time.
    for _ in 0..20 {
        let world = World::new(vec![pending("1", "run")]);
        let mut o = Opts::watch(3);
        o.interrupt_after = Some(10);
        let d = go_full(&world, &o, |_| {}, 1800, no_rate, |tx, _| async move {
            tx.send(hello(1, 10)).await.unwrap();
            ms(60_000).await; // keep the channel open
        })
        .await;
        assert_eq!(d.code(), 2);
        assert!(!d.outcome().degraded, "the hello was there: the hub is fine");
    }
}

#[tokio::test(start_paused = true)]
async fn case17_an_epoch_that_first_shows_up_late_is_adopted() {
    // The hub was not upgraded when we started (no epoch), then it was (epoch A), then its log was reset (epoch B)
    // and regrown past our cursor: the change of epoch must still be seen.
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(600, 20), |_| {}, |tx, w| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(1000).await;
        tx.send(WakeMsg::Closed).await.unwrap();
        tx.send(hello_e(1, 12, false, "A")).await.unwrap();
        ms(1000).await;
        tx.send(WakeMsg::Closed).await.unwrap();
        w.set(vec![item("1", "a"), item("2", "b")]);
        tx.send(hello_e(5, 100, false, "B")).await.unwrap();
        ms(60_000).await;
    })
    .await;
    assert_eq!(d.out, "1\ta\n+\t2\tb\n");
    assert_eq!(d.outcome().fetches, 2);
}

#[tokio::test(start_paused = true)]
async fn case18_an_absurd_timeout_is_no_timeout_and_no_panic() {
    let world = World::new(vec![item("1", "a")]);
    let mut o = Opts::follow(60, i64::MAX as u64);
    o.interrupt_after = Some(3);
    let d = go(&world, &o, |_| {}, |tx, _| async move {
        tx.send(hello(1, 10)).await.unwrap();
    })
    .await;
    assert_eq!(d.code(), 2);
}

#[tokio::test(start_paused = true)]
async fn case13b_five_failures_in_a_row_end_it_with_exit_1() {
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(600, 600), |_| {}, |tx, w| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(500).await;
        w.fail_next(&[500; 5]);
        tx.send(ev(11)).await.unwrap();
        ms(600_000).await;
    })
    .await;
    assert_eq!(d.code(), 1);
    assert_eq!(d.outcome().fetches, 6);

    // four failures and a success reset the count
    let world = World::new(vec![item("1", "a")]);
    let d = go(&world, &Opts::follow(600, 100), |_| {}, |tx, w| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(500).await;
        w.fail_next(&[500; 4]);
        w.set(vec![item("1", "a"), item("2", "b")]);
        tx.send(ev(11)).await.unwrap();
        ms(600_000).await;
    })
    .await;
    assert_eq!(d.code(), 124);
    assert_eq!(d.out, "1\ta\n+\t2\tb\n");
}

#[tokio::test(start_paused = true)]
async fn case13c_a_failing_first_fetch_falls_back_before_any_output() {
    let world = World::new(vec![item("1", "a")]);
    world.fail_next(&[404]);
    let d = go(&world, &Opts::follow(60, 10), |_| {}, |tx, _| async move {
        tx.send(hello(1, 10)).await.unwrap();
    })
    .await;
    assert_eq!(d.result.unwrap_err(), Fallback(Reason::Http(404)));
    assert_eq!(d.out, "");
}

// ----- 7.4 case 14: termination and exit codes -----

#[tokio::test(start_paused = true)]
async fn case14_watch_ends_when_nothing_is_pending_and_reprints_only_on_change() {
    let world = World::new(vec![pending("1", "run")]);
    let d = go(&world, &Opts::watch(3), |_| {}, |tx, w| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(500).await;
        tx.send(ev(11)).await.unwrap(); // nothing changed: no reprint
        ms(1000).await;
        w.set(vec![item("1", "run")]);
        tx.send(ev(12)).await.unwrap();
        ms(60_000).await;
    })
    .await;
    assert_eq!(d.code(), 0);
    assert_eq!(d.out, "block 1:run:true\nblock 1:run:false\n");
}

#[tokio::test(start_paused = true)]
async fn case14b_watch_exit_code_is_the_final_renders() {
    let failed = json!({ "id": "1", "t": "run", "pending": false, "fail": true });
    let world = World::new(vec![pending("1", "run")]);
    let f = failed.clone();
    let d = go(&world, &Opts::watch(3), |_| {}, |tx, w| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(1000).await;
        w.set(vec![f]);
        ms(60_000).await;
        drop(tx);
    })
    .await;
    assert_eq!(d.code(), 1);
    assert_eq!(d.out.lines().count(), 2);
}

#[tokio::test(start_paused = true)]
async fn case14c_fail_fast_stops_at_the_first_failure_while_others_are_pending() {
    let world = World::new(vec![pending("1", "a")]);
    let mut o = Opts::watch(3);
    o.fail_fast = true;
    let d = go(&world, &o, |_| {}, |tx, w| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(1000).await;
        w.set(vec![json!({ "id": "1", "t": "a", "pending": true, "fail": true })]);
        ms(60_000).await;
    })
    .await;
    assert_eq!(d.code(), 1);
    assert_eq!(d.out, "block 1:a:true\n");
}

#[tokio::test(start_paused = true)]
async fn case14d_fail_fast_when_already_failing_at_start() {
    let world = World::new(vec![json!({ "id": "1", "t": "a", "pending": true, "fail": true })]);
    let mut o = Opts::watch(3);
    o.fail_fast = true;
    let d = go(&world, &o, |_| {}, |tx, _| async move {
        tx.send(hello(1, 10)).await.unwrap();
    })
    .await;
    assert_eq!(d.code(), 1);
    assert_eq!(d.outcome().fetches, 1);
}

#[tokio::test(start_paused = true)]
async fn case14e_a_finished_item_at_start_prints_once_and_ends() {
    let world = World::new(vec![item("1", "run")]);
    let d = go(&world, &Opts::watch(3), |_| {}, |tx, _| async move {
        tx.send(hello(1, 10)).await.unwrap();
    })
    .await;
    assert_eq!(d.code(), 0);
    assert_eq!(d.out, "block 1:run:false\n");
    assert_eq!(d.outcome().fetches, 1);
}

#[tokio::test(start_paused = true)]
async fn case14f_follow_ends_on_timeout_count_and_interrupt() {
    // --count N: change lines only, then exit 0
    let world = World::new(vec![item("1", "a")]);
    let mut o = Opts::follow(2, 100);
    o.count = Some(2);
    let d = go(&world, &o, |_| {}, |tx, w| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(1000).await;
        w.set(vec![item("1", "a"), item("2", "b")]);
        ms(2000).await;
        w.set(vec![item("2", "b")]);
        ms(60_000).await;
        drop(tx);
    })
    .await;
    assert_eq!(d.code(), 0);
    assert_eq!(d.out, "1\ta\n+\t2\tb\n-\t1\n");

    // Ctrl-C is exit 2, even in the hello wait
    let world = World::new(vec![item("1", "a")]);
    let mut o = Opts::follow(60, 1000);
    o.interrupt_after = Some(3);
    let d = go(&world, &o, |_| {}, |tx, _| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(600_000).await;
    })
    .await;
    assert_eq!(d.code(), 2);

    // an item that left the filter prints `-` once and `+` again when it returns
    let world = World::new(vec![item("1", "a"), item("2", "b")]);
    let d = go(&world, &Opts::follow(2, 8), |_| {}, |tx, w| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(1000).await;
        w.set(vec![item("2", "b")]);
        ms(2000).await;
        w.set(vec![item("1", "a"), item("2", "b")]);
        ms(60_000).await;
    })
    .await;
    assert_eq!(d.out, "1\ta\n2\tb\n-\t1\n+\t1\ta\n");
}

#[tokio::test(start_paused = true)]
async fn follow_json_lines() {
    let world = World::new(vec![item("1", "a")]);
    let mut o = Opts::follow(60, 10);
    o.json = true;
    let d = go(&world, &o, |_| {}, |tx, w| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(500).await;
        w.set(vec![item("1", "b"), item("2", "c")]);
        tx.send(ev(11)).await.unwrap();
        ms(500).await;
        w.set(vec![item("2", "c")]);
        tx.send(ev(12)).await.unwrap();
        ms(60_000).await;
    })
    .await;
    let lines: Vec<Value> = d.out.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(
        lines,
        vec![
            json!({ "op": "snapshot", "item": item("1", "a") }),
            json!({ "op": "upsert", "item": item("1", "b") }),
            json!({ "op": "upsert", "item": item("2", "c") }),
            json!({ "op": "remove", "item": { "key": "1" } }),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn an_empty_text_snapshot_prints_nothing_and_follows_on() {
    let world = World::new(vec![]);
    let d = go(&world, &Opts::follow(60, 10), |_| {}, |tx, w| async move {
        tx.send(hello(1, 10)).await.unwrap();
        ms(500).await;
        w.set(vec![item("1", "a")]);
        tx.send(ev(11)).await.unwrap();
        ms(60_000).await;
    })
    .await;
    assert_eq!(d.out, "+\t1\ta\n");
}

#[tokio::test(start_paused = true)]
async fn a_write_error_ends_with_141() {
    struct Closed;
    impl Write for Closed {
        fn write(&mut self, _b: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let world = World::new(vec![item("1", "a")]);
    let (parsed, repo) = (Opts::follow(60, 10).parsed(), repo());
    let cfg = Config::new(&FakeCmd, &parsed, &repo, Kind::Follow, Mode::PollOnly, 60);
    let (t, clock, p2, r2) = (FakeTransport(world), FixedClock(0), parsed.clone(), repo.clone());
    let fetch = move || -> FetchFut {
        let r = FakeCmd.fetch(&t, &clock, &p2, &r2);
        Box::pin(async move { r })
    };
    let (_tx, rx) = mpsc::channel(1);
    let r = drive(fetch, rx, &FixedClock(0), &mut Closed, cfg, Box::pin(std::future::pending())).await;
    assert_eq!(r.unwrap().code, 141);
}

// ----- the public entry point, on a real runtime and a real worker thread -----

#[test]
fn run_serves_a_finished_watch_through_the_worker_thread() {
    let world = World::new(vec![item("1", "run")]);
    let (parsed, repo) = (Opts::watch(3).parsed(), repo());
    let cfg = Config::new(&FakeCmd, &parsed, &repo, Kind::Watch, Mode::PollOnly, 3);
    let (_tx, rx) = mpsc::channel(1);
    let mut out = Vec::new();
    let code = run(&FakeTransport(world.clone()), rx, &FixedClock(0), &mut out, cfg).unwrap();
    assert_eq!(code, 0);
    assert_eq!(String::from_utf8(out).unwrap(), "block 1:run:false\n");
    assert_eq!(world.fetches(), 1);
}

#[test]
fn run_falls_back_when_the_first_fetch_fails() {
    let world = World::new(vec![item("1", "run")]);
    world.fail_next(&[404]);
    let (parsed, repo) = (Opts::watch(3).parsed(), repo());
    let cfg = Config::new(&FakeCmd, &parsed, &repo, Kind::Watch, Mode::PollOnly, 3);
    let (_tx, rx) = mpsc::channel(1);
    let mut out = Vec::new();
    let r = run(&FakeTransport(world), rx, &FixedClock(0), &mut out, cfg);
    assert_eq!(r, Err(Fallback(Reason::Http(404))));
    assert!(out.is_empty());
}

// ----- 7.4 case 15: property test against a FakeWorld -----

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// Printed lines back into the map they describe.
fn replay_output(out: &str) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    for line in out.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        match f[0] {
            "+" | "~" => {
                m.insert(f[1].to_string(), f[2].to_string());
            }
            "-" => {
                m.remove(f[1]);
            }
            id => {
                m.insert(id.to_string(), f[1].to_string());
            }
        }
    }
    m
}

async fn property_case(seed: u64) {
    let world = World::new(vec![item("1", "t0"), item("2", "t0")]);
    let script_world = world.clone();
    let mut o = Opts::follow(30, 600);
    o.mode = Mode::Stream;
    let d = go(&world, &o, |_| {}, move |tx, w| async move {
        let mut rng = Lcg(seed.wrapping_mul(0x9E3779B97F4A7C15) ^ 0xABCDEF);
        let (mut hub_seq, mut next_id) = (0u64, 3u64);
        tx.send(hello(1, 0)).await.unwrap();
        for step in 0..40 {
            ms(rng.below(3000)).await;
            // mutate: add, edit or remove, and the hub numbers it
            let mut items: Vec<Value> = script_world.items.lock().unwrap().clone();
            match rng.below(3) {
                0 => {
                    items.push(item(&next_id.to_string(), &format!("n{step}")));
                    next_id += 1;
                }
                1 if !items.is_empty() => {
                    let i = rng.below(items.len() as u64) as usize;
                    let id = items[i]["id"].as_str().unwrap().to_string();
                    items[i] = item(&id, &format!("e{step}"));
                }
                _ if !items.is_empty() => {
                    let i = rng.below(items.len() as u64) as usize;
                    items.remove(i);
                }
                _ => {}
            }
            w.set(items);
            hub_seq += 1;
            let seq = hub_seq;
            // deliver: normally, dropped, duplicated, delayed (so reordered)
            match rng.below(8) {
                0 | 1 => {} // dropped
                2 => {
                    let _ = tx.send(ev(seq)).await;
                    let _ = tx.send(ev(seq)).await;
                }
                3 | 4 => {
                    let tx2 = tx.clone();
                    let delay = rng.below(5000);
                    tokio::spawn(async move {
                        ms(delay).await;
                        let _ = tx2.send(ev(seq)).await;
                    });
                }
                _ => {
                    let _ = tx.send(ev(seq)).await;
                }
            }
            // sometimes the connection drops and comes back, with whatever first/last the hub has by then
            if rng.below(10) == 0 {
                let _ = tx.send(WakeMsg::Closed).await;
                ms(rng.below(2000)).await;
                let first = 1 + rng.below(hub_seq + 1);
                let _ = tx.send(hello(first, hub_seq)).await;
            }
        }
        ms(1_000_000).await;
    })
    .await;
    assert_eq!(d.code(), 124, "seed {seed}");
    let world_state: BTreeMap<String, String> = world
        .items
        .lock()
        .unwrap()
        .iter()
        .map(|i| (i["id"].as_str().unwrap().to_string(), i["t"].as_str().unwrap().to_string()))
        .collect();
    assert_eq!(replay_output(&d.out), world_state, "seed {seed}: printed state differs from the world\n{}", d.out);
    let log = &d.outcome().cursor_log;
    assert!(log.windows(2).all(|w| w[0] <= w[1]), "seed {seed}: the cursor went back: {log:?}");
}

#[test]
fn case15_property_printed_state_converges_to_the_world() {
    for seed in 0..40 {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
        rt.block_on(property_case(seed));
    }
}

// ----- helpers -----

#[test]
fn timestamps() {
    assert_eq!(parse_ts("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(parse_ts("2000-03-01T00:00:00Z"), Some(951_868_800));
    assert_eq!(parse_ts("2024-02-29T12:00:00Z"), Some(1_709_208_000));
    assert_eq!(parse_ts("2024-02-29T12:00:00.123Z"), Some(1_709_208_000));
    assert_eq!(parse_ts("2024-02-29 12:00:00Z"), None);
    assert_eq!(parse_ts("yesterday"), None);
    assert_eq!(parse_ts("2024-13-01T00:00:00Z"), None);
}

#[test]
fn hints_read_either_time_field_and_either_id() {
    let h = hint_of(&json!({ "updated_at": "1970-01-01T00:00:10Z", "number": 7 })).unwrap();
    assert_eq!((h.at_secs, h.key.as_deref()), (10, Some("7")));
    let h = hint_of(&json!({ "at": 20_000, "id": "99" })).unwrap();
    assert_eq!((h.at_secs, h.key.as_deref()), (20, Some("99")));
    assert!(hint_of(&json!({ "kind": "pr" })).is_none());
    let snap = Snapshot { items: vec![(Key("7".into()), json!({ "updatedAt": "1970-01-01T00:00:05Z" }))], fetched_ms: 0 };
    assert!(snapshot_behind(&snap, &Hint { at_secs: 10, key: Some("7".into()) }));
    assert!(!snapshot_behind(&snap, &Hint { at_secs: 5, key: Some("7".into()) }));
    assert!(!snapshot_behind(&snap, &Hint { at_secs: 10, key: Some("8".into()) })); // not in the list: unknown
    assert!(!snapshot_behind(&snap, &Hint { at_secs: 10, key: None }));
}

// ----- the stream side, over loopback -----

#[tokio::test]
async fn spawn_stream_forwards_frames_and_reconnects_from_the_last_seq() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let mut firsts = Vec::new();
        for round in 0..2 {
            let (sock, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
            let first = match ws.next().await.unwrap().unwrap() {
                Message::Text(t) => t.as_str().to_string(),
                other => panic!("{other:?}"),
            };
            firsts.push(first);
            let frames = if round == 0 {
                vec![
                    r#"{"type":"hello","last":5,"first":1,"more":false,"epoch":"e1"}"#.to_string(),
                    r#"{"type":"event","seq":6,"event":{"repo":"o/r","kind":"pr"}}"#.to_string(),
                ]
            } else {
                vec![r#"{"type":"hello","last":9,"first":1,"more":false}"#.to_string()]
            };
            for f in frames {
                ws.send(Message::Text(f.into())).await.unwrap();
            }
            if round == 0 {
                let _ = ws.close(None).await; // the stream task must reconnect with since = 6
            } else {
                let _ = ws.next().await;
            }
        }
        firsts
    });
    let hub = Hub { stream: format!("ws://127.0.0.1:{port}/github/stream"), base: String::new(), key: Some("k-test".into()) };
    let mut rx = spawn_stream(hub, hubstream::NOW);
    let mut got = Vec::new();
    for _ in 0..4 {
        got.push(tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.expect("timed out").expect("closed"));
    }
    assert_eq!(got[0], WakeMsg::Hello(Hello { first: 1, last: 5, more: false, epoch: Some("e1".into()) }));
    assert_eq!(got[1], WakeMsg::Event { seq: 6, ev: json!({ "repo": "o/r", "kind": "pr" }) });
    assert_eq!(got[2], WakeMsg::Closed);
    assert_eq!(got[3], WakeMsg::Hello(Hello { first: 1, last: 9, more: false, epoch: None }));
    drop(rx);
    let firsts = server.await.unwrap();
    assert!(firsts[0].contains(&format!("\"since\":{}", hubstream::NOW)) && firsts[0].contains("\"touch\":true"), "{}", firsts[0]);
    assert!(firsts[1].contains("\"since\":6"), "{}", firsts[1]);
}

#[tokio::test(start_paused = true)]
async fn case14f_a_finished_item_does_not_wait_for_the_hub_hello() {
    // No hello is ever sent: a finished watch must end on the first snapshot and not sit out the 1.5 s hello wait
    // (found by the timing run: `run watch` of a finished run was slower than gh by the hub handshake).
    let world = World::new(vec![item("1", "run")]);
    let t0 = tokio::time::Instant::now();
    let d = go(&world, &Opts::watch(3), |_| {}, |_tx, _| async move {}).await;
    assert_eq!(d.code(), 0);
    assert_eq!(d.outcome().fetches, 1);
    assert!(!d.outcome().degraded, "no hub warning: the hub was never needed");
    assert!(t0.elapsed() < std::time::Duration::from_millis(500), "{:?}", t0.elapsed());
}
