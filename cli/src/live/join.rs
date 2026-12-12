//! The snapshot+stream join loop (spec 2.3, 2.4).
//!
//! Lane G. `run(transport, wake, clock, out, cfg)` owns the debounce, settle, poll, reconnect-aware cursor and
//! termination logic. The wake source is a channel (`WakeMsg`), so tests script it without a network, and time is
//! tokio's, so tests pause it. `spawn_stream` is the production wake source: it reads the hub on its own thread
//! (its own current-thread runtime), reconnects with backoff, and feeds the channel.
//!
//! How the pieces divide the work:
//! - The stream task (`spawn_stream`) reconnects (backoff 1, 2, 4 .. 60 s, reset after a stable connection) with `since` set to the
//!   last seq it forwarded, and re-requests the rest after a `more` hello. It sends `Closed` when a connection ends.
//!   The backoff resets only after a connection stayed up for `STABLE_CONNECTION`, so a hub that says hello and
//!   hangs up is not reconnected every second.
//! - `drive` (this file) keeps the cursor, detects gaps, resets and epoch changes from the `Hello`s it is given,
//!   and decides when to refetch. Events never patch state; they only wake a refetch, and the printed output
//!   always comes from snapshot-vs-snapshot comparison, so duplicates, gaps and reordering cannot print a wrong line.
//! - Fetches (blocking ureq calls) run on a scoped worker thread so the stream channel keeps being served.
//!
//! Behaviour the commands can rely on (documented where the spec is silent):
//! - `Kind::Follow`: the first snapshot is `Command::render(..).stdout` (JSON mode: one `{"op":"snapshot","item"}`
//!   line per item, from `diff(empty, snapshot)`). Later changes print `+`/`~`/`-` TAB rows (JSON mode:
//!   `{"op":"upsert","item":{..}}` and `{"op":"remove","item":{"key":".."}}`). `--count N` counts change lines,
//!   not snapshot rows. An empty text snapshot (`render` returning `Fallback(Empty)`) prints nothing: gh would
//!   reject `--follow`, so passing it through is no use.
//! - `Kind::Watch`: every refetch is rendered; the block (`Out.stdout`, header included, so the command writes
//!   "Refreshing ..." itself) is printed when it differs from the last printed one. The watch ends when
//!   `!is_pending(snapshot)` (or, with `--fail-fast`, when `Out.code == 1`) with that render's `Out.code`.
//!   A run that is already complete at start is just the first block followed by the end; the command prints gh's
//!   "has already completed" line in its own `render` if it wants it.
//! - A 403/429 waits the `retry-after` of the latest response (`gh::http::last_rate`), else 60 s. Events and
//!   ticks never shorten a wait: a failure sets a floor (`not_before`) that only a success clears.

use crate::compat::types::{
    Change, Clock, Config, Fallback, Hello, Key, Kind, Mode, Out, Reason, Res, Snapshot, Transport, WakeMsg, WakeSpec,
};
use crate::gh::http::RateInfo;
use crate::hubstream::{self, Fail, Frame, Hub};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::future::Future;
use std::io::Write;
use std::pin::Pin;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{sleep_until, Instant};

/// How long a 403/429 pauses the refetches when GitHub names no `retry-after`.
const RATE_LIMIT_WAIT: Duration = Duration::from_secs(60);
/// Give up after this many rate-limit pauses in a row (an hour), so a revoked token cannot loop forever.
const RATE_LIMIT_MAX_STREAK: u32 = 60;
/// The same for a 403 that shows quota left and no `retry-after` (ten minutes): likely not a rate limit.
const RATE_LIMIT_AMBIGUOUS_STREAK: u32 = 10;
/// The longest single wait we take from a `retry-after` header.
const RATE_LIMIT_MAX_WAIT: Duration = Duration::from_secs(3600);
/// A hub connection that stayed up this long resets the reconnect backoff.
const STABLE_CONNECTION: Duration = Duration::from_secs(10);
/// Capacity of the wake channel fed by the stream thread.
const WAKE_CAP: usize = 4096;
/// Exit code when stdout is closed under us (a reader that went away), as `watch` and `tail` do.
const BROKEN_PIPE: i32 = 141;

type FetchFut = Pin<Box<dyn Future<Output = Res<Snapshot>>>>;

/// Run a follow or watch to its end and return the exit code (0 ok, 1 failure, 2 Ctrl-C, 8 pending, 124 timeout).
/// `Err(Fallback)` only before the first byte is printed, so the caller can exec gh instead.
pub fn run(transport: &dyn Transport, wake: mpsc::Receiver<WakeMsg>, clock: &dyn Clock, out: &mut dyn Write, cfg: Config) -> Res<i32> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|_| Fallback(Reason::Hub))?;
    std::thread::scope(|scope| {
        // Fetches run on one scoped worker thread: the transport is blocking (ureq) and borrowed, so it cannot go
        // through `spawn_blocking`. The loop awaits the reply and keeps serving the stream meanwhile.
        let (req_tx, req_rx) = std::sync::mpsc::channel::<tokio::sync::oneshot::Sender<Res<Snapshot>>>();
        scope.spawn(move || {
            for reply in req_rx {
                let _ = reply.send(cfg.command.fetch(transport, clock, cfg.parsed, cfg.repo));
            }
        });
        let fetch = move || -> FetchFut {
            let (tx, rx) = tokio::sync::oneshot::channel();
            if req_tx.send(tx).is_err() {
                return Box::pin(async { Err(Fallback(Reason::Hub)) });
            }
            Box::pin(async move { rx.await.unwrap_or(Err(Fallback(Reason::Hub))) })
        };
        rt.block_on(async {
            // Register the SIGINT handler now, not when the loop first polls it, so a Ctrl-C during a fetch counts.
            let mut ctrl_c = Box::pin(tokio::signal::ctrl_c());
            let _ = tokio::time::timeout(Duration::ZERO, &mut ctrl_c).await;
            let interrupt: Pin<Box<dyn Future<Output = ()> + '_>> = Box::pin(async move {
                let _ = ctrl_c.await;
            });
            drive_with(fetch, wake, clock, out, cfg, interrupt, crate::gh::http::last_rate).await.map(|o| o.code)
        })
    })
}

/// What `drive` reports: the exit code and (for the tests) how many fetches ran and every cursor value taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Outcome {
    pub code: i32,
    pub fetches: usize,
    pub cursor_log: Vec<u64>,
    /// The hub was unavailable at some point and the one warning was printed.
    pub degraded: bool,
    /// A 403/429 pause happened and its one warning was printed.
    pub rate_limited: bool,
}

/// Why `apply` stopped: the watch is over, or this snapshot could not be shown (counted like a failed fetch).
enum Stop {
    Exit(i32),
    Fail(Reason),
}

/// A refetch that is wanted. Wakes merge into one: the earliest `due` wins.
struct Want {
    due: Instant,
    /// Triggered by a hub event (so an empty diff is retried by the settle rule).
    evented: bool,
    hint: Option<Hint>,
    /// The running settle sequence: when its first refetch ran and which retry this is.
    settle: Option<(Instant, usize)>,
}

/// What an event says about when and which item changed, for the "snapshot is behind" check.
#[derive(Clone)]
struct Hint {
    at_secs: i64,
    key: Option<String>,
}

struct J<'a, F> {
    cfg: Config<'a>,
    clock: &'a dyn Clock,
    out: &'a mut dyn Write,
    fetch: F,
    spec: Option<WakeSpec>,
    prev: Snapshot,
    emitted: HashSet<Key>,
    last_block: Option<String>,
    cursor: u64,
    /// The cursor when the current connection started (at the last `Closed` or processed `Hello`): a replay's
    /// first seq is compared with it, because the replayed events have already moved `cursor` when `Hello` arrives.
    conn_base: u64,
    epoch: Option<String>,
    have_hello: bool,
    warned_hub: bool,
    warned_rate: bool,
    fails: u32,
    rl_streak: u32,
    /// No refetch before this instant: set by a failure (backoff or rate-limit pause), never lowered by a wake, and
    /// cleared by the next success. Events and ticks still mark the item dirty, but must not shorten the wait.
    not_before: Option<Instant>,
    /// Where the rate-limit headers of the latest response come from (`gh::http::last_rate` in production).
    rate: fn() -> RateInfo,
    want: Option<Want>,
    next_poll: Option<Instant>,
    rows: usize,
    fetches: usize,
    cursor_log: Vec<u64>,
}

/// The rate-limit headers when nobody tells us (tests): nothing known.
fn no_rate() -> RateInfo { RateInfo { remaining: -1, retry_after: 0 } }

/// The whole algorithm. `fetch` produces one snapshot per call; `interrupt` completes on Ctrl-C.
pub(crate) async fn drive<F>(
    fetch: F,
    wake: mpsc::Receiver<WakeMsg>,
    clock: &dyn Clock,
    out: &mut dyn Write,
    cfg: Config<'_>,
    interrupt: Pin<Box<dyn Future<Output = ()> + '_>>,
) -> Res<Outcome>
where
    F: FnMut() -> FetchFut,
{
    drive_with(fetch, wake, clock, out, cfg, interrupt, no_rate).await
}

/// `drive` with a source for the rate-limit headers of the latest response.
pub(crate) async fn drive_with<F>(
    fetch: F,
    mut wake: mpsc::Receiver<WakeMsg>,
    clock: &dyn Clock,
    out: &mut dyn Write,
    cfg: Config<'_>,
    mut interrupt: Pin<Box<dyn Future<Output = ()> + '_>>,
    rate: fn() -> RateInfo,
) -> Res<Outcome>
where
    F: FnMut() -> FetchFut,
{
    let start = Instant::now();
    let spec = cfg.command.wake(cfg.parsed, cfg.repo);
    let mut j = J {
        cfg, clock, out, fetch, spec,
        prev: Snapshot::default(), emitted: HashSet::new(), last_block: None,
        cursor: 0, conn_base: 0, epoch: None, have_hello: false,
        warned_hub: false, warned_rate: false, fails: 0, rl_streak: 0, not_before: None, rate,
        want: None, next_poll: None, rows: 0, fetches: 0, cursor_log: Vec::new(),
    };
    let mut wake_open = cfg.mode == Mode::Stream && j.spec.is_some();
    let deadline = match (cfg.kind, cfg.parsed.follow.as_ref().and_then(|f| f.timeout_secs)) {
        // An absurd --timeout (Instant overflow) is no timeout at all.
        (Kind::Follow, Some(s)) => start.checked_add(Duration::from_secs(s)),
        _ => None,
    };

    // Step 1b (watches only): look before subscribing. A run or a PR whose checks are already finished has nothing
    // to wait for, so it must not pay for the hub's hello (a TLS and WebSocket handshake, measured 200 ms: `run
    // watch` of a finished run was slower than gh because of it). A snapshot that is still pending is dropped and
    // taken again after the hello, as step 3 says, so no change can fall between "fetched" and "subscribed".
    if wake_open && cfg.kind == Kind::Watch {
        j.fetches += 1;
        let early = tokio::select! {
            _ = interrupt.as_mut() => return Ok(j.outcome(2)),
            r = (j.fetch)() => r?,
        };
        let code = j.render(&early).map(|o| o.code).unwrap_or(0);
        if !cfg.command.is_pending(&early) || (cfg.parsed.fail_fast && code == 1) {
            if let Err(code) = j.print_first(&early)? {
                return Ok(j.outcome(code));
            }
            return Ok(j.outcome(code));
        }
    }

    // Step 2: subscribe first. Wait for the hello (the stream task is already connecting) for at most 1.5 s.
    if wake_open {
        // Counted from now, not from the start: the early fetch above may have used up the whole wait. And a
        // message that is already queued wins over the timer (`biased`), so a hello that arrived in time is read.
        let hello_by = Instant::now() + Duration::from_millis(cfg.hello_timeout_ms);
        loop {
            tokio::select! {
                biased;
                _ = interrupt.as_mut() => return Ok(j.outcome(2)),
                m = wake.recv() => match m {
                    Some(WakeMsg::Hello(h)) => { j.first_hello(&h); break; }
                    Some(WakeMsg::Closed) => { j.warn_hub(); break; }
                    None => { j.warn_hub(); wake_open = false; break; }
                    // Anything before the hello predates the snapshot we are about to take.
                    Some(_) => {}
                },
                _ = sleep_until(hello_by) => { j.warn_hub(); break; }
            }
        }
    }

    // Step 3: snapshot second. A failure here is still before the first byte, so gh can take over.
    j.fetches += 1;
    let snap = (j.fetch)().await?;
    if let Err(code) = j.print_first(&snap)? {
        return Ok(j.outcome(code));
    }
    j.next_poll = Some(Instant::now() + j.poll_interval(&snap));
    j.prev = snap;
    if cfg.kind == Kind::Watch {
        // Already finished at the start (or already failing with --fail-fast): the first block was the last one.
        let code = j.render(&j.prev).map(|o| o.code).unwrap_or(0);
        if !cfg.command.is_pending(&j.prev) || (cfg.parsed.fail_fast && code == 1) {
            return Ok(j.outcome(code));
        }
    }

    // Step 4: the main loop.
    loop {
        let now = Instant::now();
        if deadline.is_some_and(|d| now >= d) {
            return Ok(j.outcome(124));
        }
        if j.next_poll.is_some_and(|p| now >= p) {
            j.next_poll = None;
            j.wake_plain(now);
        }
        if j.want.as_ref().is_some_and(|w| w.due <= now) {
            if let Err(code) = j.do_fetch().await {
                return Ok(j.outcome(code));
            }
            continue;
        }
        let far = now + Duration::from_secs(3600);
        let wake_at = [j.want.as_ref().map(|w| w.due), j.next_poll, deadline].into_iter().flatten().min().unwrap_or(far);
        tokio::select! {
            _ = interrupt.as_mut() => return Ok(j.outcome(2)),
            m = wake.recv(), if wake_open => match m {
                Some(m) => j.on_msg(m),
                None => { wake_open = false; j.on_closed(); }
            },
            _ = sleep_until(wake_at) => {}
        }
    }
}

impl<F> J<'_, F>
where
    F: FnMut() -> FetchFut,
{
    fn outcome(&self, code: i32) -> Outcome {
        Outcome {
            code,
            fetches: self.fetches,
            cursor_log: self.cursor_log.clone(),
            degraded: self.warned_hub,
            rate_limited: self.warned_rate,
        }
    }

    fn warn_hub(&mut self) {
        if !self.warned_hub {
            self.warned_hub = true;
            eprintln!("gh-live: hub unavailable, polling");
        }
    }

    fn set_cursor(&mut self, v: u64) {
        if self.cursor_log.last() != Some(&v) {
            self.cursor_log.push(v);
        }
        self.cursor = v;
    }

    fn poll_interval(&self, snap: &Snapshot) -> Duration {
        let secs = if self.cfg.command.is_pending(snap) { self.cfg.poll_secs.min(self.cfg.pending_poll_secs) } else { self.cfg.poll_secs };
        Duration::from_secs(secs.max(1))
    }

    // ----- wakes -----

    /// A refetch with no event behind it (poll, gap, reset): as soon as possible, no settling.
    fn wake_plain(&mut self, now: Instant) {
        let floor = self.not_before;
        match &mut self.want {
            Some(w) => w.due = clamp(w.due.min(now), floor),
            None => self.want = Some(Want { due: clamp(now, floor), evented: false, hint: None, settle: None }),
        }
    }

    /// An event for us: debounce, and cancel any running settle sequence.
    fn wake_event(&mut self, hint: Option<Hint>) {
        let due = Instant::now() + Duration::from_millis(self.cfg.debounce_ms);
        let due = clamp(self.want.as_ref().map_or(due, |w| w.due.min(due)), self.not_before);
        self.want = Some(Want { due, evented: true, hint, settle: None });
    }

    fn on_msg(&mut self, m: WakeMsg) {
        match m {
            WakeMsg::Tick => self.wake_plain(Instant::now()),
            WakeMsg::Closed => self.on_closed(),
            WakeMsg::Hello(h) => self.on_hello(&h),
            WakeMsg::Event { seq, ev } => self.on_event(seq, &ev),
        }
    }

    fn on_closed(&mut self) {
        self.conn_base = self.cursor;
        self.warn_hub();
    }

    /// The first hello: either at the start (before the snapshot) or late (after a degraded start).
    fn first_hello(&mut self, h: &Hello) {
        self.have_hello = true;
        self.set_cursor(h.last);
        self.conn_base = h.last;
        self.epoch = h.epoch.clone();
    }

    fn on_hello(&mut self, h: &Hello) {
        if !self.have_hello {
            // The hub came back after a start without it: changes in the meantime had no wake, so refetch once.
            self.first_hello(h);
            self.wake_plain(Instant::now());
            return;
        }
        let epoch_changed = matches!((&self.epoch, &h.epoch), (Some(a), Some(b)) if a != b);
        let reset = h.last < self.cursor || epoch_changed;
        if reset {
            // The hub's log was reset (possibly regrown past our cursor): one refetch, and start over from its end.
            // Events replayed from a reset log are wakes at most, never authoritative.
            self.wake_plain(Instant::now());
            self.set_cursor(h.last);
            if h.epoch.is_some() {
                self.epoch = h.epoch.clone();
            }
        } else {
            if self.conn_base > 0 && h.first > self.conn_base + 1 {
                // Events conn_base+1 .. first-1 were dropped from the hub before we read them.
                self.wake_plain(Instant::now());
            }
            if !h.more {
                self.set_cursor(self.cursor.max(h.last));
            }
            // A hub that did not send an epoch before (not upgraded yet) and now does: adopt it, so the next
            // change of it is seen.
            if self.epoch.is_none() && h.epoch.is_some() {
                self.epoch = h.epoch.clone();
            }
        }
        self.conn_base = self.cursor;
    }

    fn on_event(&mut self, seq: u64, ev: &Value) {
        if !self.have_hello {
            return;
        }
        if seq <= self.cursor {
            return; // a duplicate (an optimisation: correctness comes from snapshot diffing)
        }
        self.set_cursor(seq);
        let Some(spec) = self.spec else { return };
        let repo_ok = ev.get("repo").and_then(Value::as_str).is_some_and(|r| self.cfg.repo.same_as(r));
        let kind_ok = ev.get("kind").and_then(Value::as_str).is_some_and(|k| spec.kinds.contains(&k));
        if repo_ok && kind_ok && (spec.predicate)(ev, self.cfg.parsed) {
            self.wake_event(hint_of(ev));
        }
    }

    // ----- fetching and printing -----

    fn render(&self, snap: &Snapshot) -> Res<Out> {
        self.cfg.command.render(snap, self.cfg.parsed, self.clock)
    }

    fn io(&mut self, text: &str) -> Result<(), Stop> {
        let ok = self.out.write_all(text.as_bytes()).and_then(|_| self.out.flush());
        ok.map_err(|_| Stop::Exit(BROKEN_PIPE))
    }

    /// Print the first snapshot. `Err(Fallback)` before any byte; `Ok(Err(code))` when the watch is already over.
    fn print_first(&mut self, snap: &Snapshot) -> Res<Result<(), i32>> {
        let text = match self.cfg.kind {
            Kind::Follow => {
                self.emitted = snap.items.iter().map(|(k, _)| k.clone()).collect();
                if self.cfg.parsed.json.is_some() {
                    let mut s = String::new();
                    for ch in self.cfg.command.diff(&Snapshot::default(), snap, self.cfg.parsed) {
                        if let Change::Upsert(_, row) = ch {
                            s.push_str(&json!({ "op": "snapshot", "item": row.json }).to_string());
                            s.push('\n');
                        }
                    }
                    s
                } else {
                    match self.render(snap) {
                        Ok(o) => {
                            if !o.stderr.is_empty() { eprint!("{}", o.stderr); }
                            o.stdout
                        }
                        Err(Fallback(Reason::Empty)) => String::new(),
                        Err(e) => return Err(e),
                    }
                }
            }
            Kind::Watch => {
                let o = self.render(snap)?;
                if !o.stderr.is_empty() { eprint!("{}", o.stderr); }
                self.last_block = Some(o.stdout.clone());
                o.stdout
            }
        };
        Ok(match self.io(&text) {
            Err(Stop::Exit(code)) => Err(code),
            _ => Ok(()),
        })
    }

    /// Run the wanted refetch. `Err(code)` ends the watch.
    async fn do_fetch(&mut self) -> Result<(), i32> {
        let Some(w) = self.want.take() else { return Ok(()) };
        self.fetches += 1;
        let result = match (self.fetch)().await {
            Ok(snap) => self.apply(snap, &w),
            Err(Fallback(reason)) => Err(Stop::Fail(reason)),
        };
        match result {
            Ok(()) => {
                self.fails = 0;
                self.rl_streak = 0;
                self.not_before = None;
                Ok(())
            }
            Err(Stop::Exit(code)) => Err(code),
            Err(Stop::Fail(reason)) => self.on_fail(reason, w),
        }
    }

    /// Step 8: a failure after the first output. Rate limits wait (as long as GitHub's `retry-after` says, else a
    /// minute), other errors back off, five in a row end it. The wait is a floor (`not_before`) that events and
    /// ticks cannot lower, so neither the pause nor the backoff is cut short while the hub is busy.
    fn on_fail(&mut self, reason: Reason, mut w: Want) -> Result<(), i32> {
        let delay = if matches!(reason, Reason::Http(403) | Reason::Http(429)) {
            let rate = (self.rate)();
            // A 403 with quota left and no `retry-after` may be a permission error rather than a limit: wait for it
            // too (a secondary limit looks the same), but give up much sooner.
            let ambiguous = reason == Reason::Http(403) && rate.remaining > 0 && rate.retry_after == 0;
            self.rl_streak += 1;
            if !self.warned_rate {
                self.warned_rate = true;
                eprintln!("gh-live: GitHub is rate limiting us, waiting");
            }
            if self.rl_streak > if ambiguous { RATE_LIMIT_AMBIGUOUS_STREAK } else { RATE_LIMIT_MAX_STREAK } {
                eprintln!("gh-live: still rate limited, giving up");
                return Err(1);
            }
            match rate.retry_after {
                0 => RATE_LIMIT_WAIT,
                secs => Duration::from_secs(secs.clamp(1, RATE_LIMIT_MAX_WAIT.as_secs())),
            }
        } else {
            self.fails += 1;
            if self.fails >= self.cfg.max_failures {
                eprintln!("gh-live: fetch failed {} times in a row ({reason}), giving up", self.fails);
                return Err(1);
            }
            Duration::from_secs((1u64 << (self.fails - 1).min(5)).min(30))
        };
        let until = Instant::now() + delay;
        self.not_before = Some(until);
        w.due = until;
        self.want = Some(w);
        Ok(())
    }

    /// Show a fresh snapshot, then schedule the next poll and the settle retry.
    fn apply(&mut self, snap: Snapshot, w: &Want) -> Result<(), Stop> {
        let changed = match self.cfg.kind {
            Kind::Follow => self.apply_follow(&snap)?,
            Kind::Watch => self.apply_watch(&snap)?,
        };
        let now = Instant::now();
        self.next_poll = Some(now + self.poll_interval(&snap));
        if w.evented {
            let behind = w.hint.as_ref().is_some_and(|h| snapshot_behind(&snap, h));
            if !changed || behind {
                let (origin, idx) = match w.settle {
                    Some((origin, i)) => (origin, i + 1),
                    None => (now, 0),
                };
                if let Some(ms) = self.cfg.settle_ms.get(idx) {
                    self.want = Some(Want {
                        due: origin + Duration::from_millis(*ms),
                        evented: true,
                        hint: w.hint.clone(),
                        settle: Some((origin, idx)),
                    });
                }
            }
        }
        self.prev = snap;
        Ok(())
    }

    fn apply_follow(&mut self, next: &Snapshot) -> Result<bool, Stop> {
        let changes = self.cfg.command.diff(&self.prev, next, self.cfg.parsed);
        let as_json = self.cfg.parsed.json.is_some();
        for ch in &changes {
            let line = match ch {
                Change::Upsert(key, row) => {
                    let marker = if self.emitted.insert(key.clone()) { '+' } else { '~' };
                    if as_json { json!({ "op": "upsert", "item": row.json }).to_string() } else { format!("{marker}\t{}", row.text) }
                }
                Change::Remove(key) => {
                    self.emitted.remove(key);
                    if as_json { json!({ "op": "remove", "item": { "key": key.0 } }).to_string() } else { format!("-\t{}", key.0) }
                }
            };
            self.io(&format!("{line}\n"))?;
            self.rows += 1;
            if self.cfg.parsed.follow.as_ref().and_then(|f| f.count).is_some_and(|n| self.rows >= n) {
                return Err(Stop::Exit(0));
            }
        }
        Ok(!changes.is_empty())
    }

    fn apply_watch(&mut self, next: &Snapshot) -> Result<bool, Stop> {
        let o = self.render(next).map_err(|f| Stop::Fail(f.0))?;
        let changed = self.last_block.as_deref() != Some(o.stdout.as_str());
        if changed {
            if !o.stderr.is_empty() { eprint!("{}", o.stderr); }
            self.io(&o.stdout)?;
            self.last_block = Some(o.stdout.clone());
        }
        if !self.cfg.command.is_pending(next) || (self.cfg.parsed.fail_fast && o.code == 1) {
            return Err(Stop::Exit(o.code));
        }
        Ok(changed)
    }
}

/// `due`, but not before the floor a failure set.
fn clamp(due: Instant, floor: Option<Instant>) -> Instant {
    floor.map_or(due, |f| due.max(f))
}

// ----- event hints -----

/// The time and item an event names, if it carries any: `updated_at` (a touch event) or `at`, and `number` or `id`.
fn hint_of(ev: &Value) -> Option<Hint> {
    let at = ev.get("updated_at").or_else(|| ev.get("at"))?;
    let at_secs = match at {
        Value::String(s) => parse_ts(s)?,
        Value::Number(n) => n.as_i64()? / 1000,
        _ => return None,
    };
    let key = ev.get("number").or_else(|| ev.get("id")).map(|v| match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    });
    Some(Hint { at_secs, key })
}

/// True when the event's item is in the snapshot with an `updatedAt` older than the event: GitHub's read side has
/// not caught up yet. Items we cannot find or date do not count (the empty-diff rule still applies to them).
fn snapshot_behind(snap: &Snapshot, hint: &Hint) -> bool {
    let Some(key) = &hint.key else { return false };
    snap.items
        .iter()
        .find(|(k, _)| &k.0 == key)
        .and_then(|(_, v)| v.get("updatedAt").and_then(Value::as_str))
        .and_then(parse_ts)
        .is_some_and(|updated| updated < hint.at_secs)
}

/// `2024-05-01T12:34:56Z` (optionally with fractional seconds) as seconds since the epoch. Private on purpose: the
/// join loop must not depend on `render::time` (another lane) for this one comparison.
fn parse_ts(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' || !s.ends_with('Z') {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d, hh, mm, ss) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // days from civil (Howard Hinnant)
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
}

// ----- the stream side -----

/// Connect to the hub (`hubstream::session_with`, `touch = true`) on a thread of its own and forward its frames as
/// `WakeMsg`s: `Hello`, `Event`, and `Closed` whenever a connection ends. It reconnects with backoff (1, 2, 4 .. 60 s,
/// reset after a connection that stayed up 10 s) from the last seq it forwarded, fetches the rest after a `more` hello, and stops when the
/// receiver is dropped or the hub rejects the key (`Closed`, then the channel closes). It needs no tokio runtime
/// from the caller. If the thread cannot start the channel is already closed, which `run` treats as "hub unavailable".
pub fn spawn_stream(hub: Hub, since: u64) -> mpsc::Receiver<WakeMsg> {
    let (tx, rx) = mpsc::channel(WAKE_CAP);
    let _ = std::thread::Builder::new().name("gh-live-stream".into()).spawn(move || {
        if let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
            rt.block_on(stream_loop(&hub, since, tx));
        }
    });
    rx
}

/// Forward one message without waiting. If the channel is full the message is lost, so the next one that fits is
/// preceded by a `Tick` (a refetch): correctness never depends on a single event arriving.
fn push(tx: &mpsc::Sender<WakeMsg>, lost: &mut bool, m: WakeMsg) {
    if *lost && tx.try_send(WakeMsg::Tick).is_ok() {
        *lost = false;
    }
    if let Err(mpsc::error::TrySendError::Full(_)) = tx.try_send(m) {
        *lost = true;
    }
}

async fn stream_loop(hub: &Hub, since0: u64, tx: mpsc::Sender<WakeMsg>) {
    let (mut since, mut backoff, mut lost) = (since0, 1u64, false);
    loop {
        let (mut again, start) = (false, since);
        let connected = std::time::Instant::now();
        let mut on_frame = |f: Frame| {
            match f {
                Frame::Event(seq, ev, _) => {
                    if since != hubstream::NOW && seq <= since { return true; }
                    since = seq;
                    push(&tx, &mut lost, WakeMsg::Event { seq, ev });
                }
                Frame::Hello { last, first, more, epoch } => {
                    if since == hubstream::NOW || since > last { since = last; }
                    else if !more { since = since.max(last); }
                    push(&tx, &mut lost, WakeMsg::Hello(Hello { first, last, more, epoch }));
                    if more && since != start { again = true; return false; }
                }
            }
            true
        };
        let res = tokio::select! {
            _ = tx.closed() => return,
            r = hubstream::session_with(hub, start, true, None, &mut on_frame) => r,
        };
        // `on_frame` borrows the cursor and the flags until here; a connection that held is a healthy one.
        if connected.elapsed() >= STABLE_CONNECTION { backoff = 1; }
        match res {
            Ok(_) if again => continue,
            Ok(_) => return,
            Err(Fail::Unauthorized) => {
                let _ = tx.send(WakeMsg::Closed).await;
                return;
            }
            Err(Fail::Other(_)) => {
                if tx.send(WakeMsg::Closed).await.is_err() {
                    return;
                }
                tokio::select! {
                    _ = tx.closed() => return,
                    _ = tokio::time::sleep(Duration::from_secs(backoff)) => {}
                }
                backoff = (backoff * 2).min(60);
            }
        }
    }
}

#[cfg(test)]
#[path = "join_tests.rs"]
mod tests;
