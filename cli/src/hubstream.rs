//! Hub stream client: hub URL and key lookup, the WebSocket session and the reconnecting `follow` loop.
//!
//! Lane A (skeleton). This is `main.rs` code moved here without behaviour changes, plus: `Hub.base`
//! (the `https://host` the REST side of the hub lives at), `Frame::Hello.epoch` (parsed, ignored if absent),
//! `config_owners()`, `first_frame()` and `session_with()` (a `session` that can ask for `touch` events).
//! The CLI sends `User-Agent: gh-live/<version>`; the hub answers with its version and protocol in the 101
//! response and in hello, and `note_hub` says on stderr when either side should update.
//! The hub key must never be printed: `Hub` has a redacting `Debug` and no error text may contain it.

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::time::{sleep, timeout_at, Instant};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{header::USER_AGENT, HeaderValue};
use tokio_tungstenite::tungstenite::Message;

/// `since` that asks the hub for no replay: "start from now".
pub(crate) const NOW: u64 = 9_007_199_254_740_991;

/// This CLI's version: cli/Cargo.toml's, which the release tag must match (release.yml).
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The stream protocol this CLI speaks (docs/protocol.md). The hub says its own; raise both whenever behaviour on
/// the wire changes. A hub that reports a version but no protocol speaks 1.
pub(crate) const PROTOCOL: u64 = 1;
/// The oldest hub this CLI works with: every gh-live (and ghwh) hub so far. Raise it when the CLI comes to need
/// something older hubs lack: they are then asked to update. Upgrade the hub first; it serves older CLIs.
pub(crate) const OLDEST_HUB: &str = "0.1.0";

#[derive(Debug)]
pub(crate) enum Fail { Unauthorized, Other(String) }

/// Hub stream URL and key: flag / env first, then the config file `gh-live setup` writes.
/// `base` is the same hub as `https://host` (`http://` for localhost), for the hub's HTTP side.
pub(crate) struct Hub { pub stream: String, pub base: String, pub key: Option<String> }

/// Debug output never shows the key, only whether there is one.
impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hub")
            .field("stream", &self.stream)
            .field("base", &self.base)
            .field("key", &self.key.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// `GH_LIVE_<name>`, else the old `GHWH_<name>` (gh-live was called ghwh), ignoring empty values.
pub(crate) fn env(name: &str) -> Option<String> {
    [format!("GH_LIVE_{name}"), format!("GHWH_{name}")].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
}

/// $GH_LIVE_CONFIG, else gh-live/config.json under $XDG_CONFIG_HOME or ~/.config, else the old ghwh/config.json there
/// if only that one exists. Same lookup as setup/lib.ts.
pub(crate) fn config_path() -> Option<PathBuf> {
    if let Some(p) = env("CONFIG") { return Some(PathBuf::from(p)); }
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).or_else(|| {
        std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(|h| PathBuf::from(h).join(".config"))
    })?;
    let new = base.join("gh-live").join("config.json");
    let old = base.join("ghwh").join("config.json");
    Some(if !new.exists() && old.exists() { old } else { new })
}

/// Split a hub URL into (secure, host and path without the hub's own suffixes).
/// https://host, host, wss://host/github/stream, https://host/mcp → (true, "host").
fn split_hub(url: &str) -> (bool, &str) {
    let url = url.trim().trim_end_matches('/');
    let (secure, rest) = match url.split_once("://") {
        Some(("http", r)) | Some(("ws", r)) => (false, r),
        Some((_, r)) => (true, r),
        None => if url.starts_with("localhost") || url.starts_with("127.0.0.1") { (false, url) } else { (true, url) },
    };
    (secure, rest.trim_end_matches("/github/stream").trim_end_matches("/github").trim_end_matches("/mcp"))
}

/// https://host, host, wss://host/github/stream … → wss://host/github/stream
pub(crate) fn stream_url(url: &str) -> String {
    let (secure, rest) = split_hub(url);
    format!("{}://{rest}/github/stream", if secure { "wss" } else { "ws" })
}

/// https://host, host, wss://host/github/stream … → https://host (`http://` for localhost and plain ws/http inputs).
pub(crate) fn base_url(url: &str) -> String {
    let (secure, rest) = split_hub(url);
    format!("{}://{rest}", if secure { "https" } else { "http" })
}

/// The parsed config file, if there is one and it is JSON. Never print it: it holds the key.
fn read_config() -> Option<Value> {
    config_path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str(&t).ok())
}

pub(crate) fn hub(flag: Option<String>) -> Result<Hub, String> {
    let file = read_config();
    let from_file = |k: &str| file.as_ref().and_then(|f| f.get(k)).and_then(Value::as_str).map(str::to_string).filter(|v| !v.is_empty());
    let url = flag.or_else(|| env("URL")).or_else(|| from_file("url")).ok_or_else(|| {
        format!("no hub configured: run `bunx gh-live setup`, or set GH_LIVE_URL (and GH_LIVE_KEY){}",
            config_path().map(|p| format!(" — looked in {}", p.display())).unwrap_or_default())
    })?;
    Ok(Hub { stream: stream_url(&url), base: base_url(&url), key: env("KEY").or_else(|| from_file("key")) })
}

/// Lowercased `apps[].owner` of a parsed config.json (the owners that have a GitHub App on the hub).
fn owners_of(config: &Value) -> Vec<String> {
    config.get("apps").and_then(Value::as_array).map(|apps| {
        apps.iter().filter_map(|a| a.get("owner").and_then(Value::as_str)).map(str::to_ascii_lowercase).collect()
    }).unwrap_or_default()
}

/// Lowercased `apps[].owner` from config.json; empty on any error (no file, bad JSON, no apps).
/// `compat::fast_owner` and the watch commands use it to decide between the hub stream and polling.
pub(crate) fn config_owners() -> Vec<String> {
    read_config().map(|c| owners_of(&c)).unwrap_or_default()
}

/// The first frame a client sends: `{"since":N,"all":true[,"auth":KEY][,"touch":true]}`.
/// `touch` opts in to the hub's `touch` events; a hub that does not know the field ignores it.
pub(crate) fn first_frame(since: u64, touch: bool, key: Option<&str>) -> String {
    let mut hello = json!({ "since": since, "all": true });
    if let Some(k) = key { hello["auth"] = k.into(); }
    if touch { hello["touch"] = true.into(); }
    hello.to_string()
}

pub(crate) fn read_state(p: &Path) -> Option<u64> { std::fs::read_to_string(p).ok()?.trim().parse().ok() }

pub(crate) fn write_state(p: &Path, seq: u64) -> std::io::Result<()> {
    if let Some(dir) = p.parent() { if !dir.as_os_str().is_empty() { std::fs::create_dir_all(dir)?; } }
    let tmp = p.with_extension("tmp");
    std::fs::write(&tmp, format!("{seq}\n"))?;
    std::fs::rename(tmp, p)
}

/// What a connection reports back to the caller.
pub(crate) enum Frame {
    /// seq, the event, and when the hub received it (unix ms; None from a hub that does not send times yet).
    Event(u64, Value, Option<u64>),
    /// `epoch` is None on a hub that does not send one yet.
    Hello { last: u64, first: u64, more: bool, epoch: Option<String> },
}

/// A hub frame as a `Frame`: `event` needs `seq` and `event`; `hello` fields default to 0/false and `epoch` to None
/// (an older hub sends none). Anything else (pong, unknown types) is None.
fn decode(v: &Value) -> Option<Frame> {
    match v.get("type").and_then(Value::as_str)? {
        "event" => Some(Frame::Event(v.get("seq").and_then(Value::as_u64)?, v.get("event")?.clone(), v.get("at").and_then(Value::as_u64))),
        "hello" => Some(Frame::Hello {
            last: v.get("last").and_then(Value::as_u64).unwrap_or(0),
            first: v.get("first").and_then(Value::as_u64).unwrap_or(0),
            more: v.get("more").and_then(Value::as_bool).unwrap_or(false),
            epoch: v.get("epoch").and_then(Value::as_str).map(str::to_string),
        }),
        _ => None,
    }
}

/// One connection: authenticate, then hand every frame to `on` until it returns false, the socket
/// ends, or `deadline` passes. Returns Ok(true) if `on` asked to stop, Ok(false) at the deadline.
pub(crate) async fn session(hub: &Hub, since: u64, deadline: Option<Instant>, on: &mut dyn FnMut(Frame) -> bool) -> Result<bool, Fail> {
    session_with(hub, since, false, deadline, on).await
}

/// `session`, optionally asking the hub for `touch` events too (see `first_frame`).
pub(crate) async fn session_with(hub: &Hub, since: u64, touch: bool, deadline: Option<Instant>, on: &mut dyn FnMut(Frame) -> bool) -> Result<bool, Fail> {
    let fail = |e: tokio_tungstenite::tungstenite::Error| Fail::Other(format!("connect {}: {e}", hub.stream));
    let mut request = hub.stream.as_str().into_client_request().map_err(fail)?;
    // Which gh-live is asking. Hubs need nothing of it, so the ones that predate it take it too.
    request.headers_mut().insert(USER_AGENT, HeaderValue::from_static(concat!("gh-live/", env!("CARGO_PKG_VERSION"))));
    let connect = tokio_tungstenite::connect_async(request);
    let (mut ws, response) = match deadline {
        Some(d) => match timeout_at(d, connect).await { Ok(r) => r, Err(_) => return Ok(false) },
        None => connect.await,
    }
    .map_err(fail)?;
    // The hub's version, before any event (a `wait` may stop before hello). Older hubs send none.
    let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok());
    note_hub(hub, header("x-gh-live-version"), header("x-gh-live-protocol").and_then(|p| p.trim().parse().ok()));
    let hello = first_frame(since, touch, hub.key.as_deref());
    ws.send(Message::Text(hello.into())).await.map_err(|e| Fail::Other(format!("send: {e}")))?;
    let mut ping = tokio::time::interval(Duration::from_secs(30));
    ping.tick().await;
    loop {
        let next = async {
            tokio::select! {
                m = ws.next() => Some(m),
                _ = ping.tick() => None,
            }
        };
        let got = match deadline {
            Some(d) => match timeout_at(d, next).await { Ok(g) => g, Err(_) => return Ok(false) },
            None => next.await,
        };
        let msg = match got {
            None => { ws.send(Message::Text("ping".into())).await.map_err(|e| Fail::Other(format!("ping: {e}")))?; continue; }
            Some(None) => return Err(Fail::Other("connection closed".into())),
            Some(Some(Err(e))) => return Err(Fail::Other(format!("read: {e}"))),
            Some(Some(Ok(m))) => m,
        };
        match msg {
            Message::Text(t) => {
                let Ok(v) = serde_json::from_str::<Value>(t.as_str()) else { continue }; // "pong"
                let Some(frame) = decode(&v) else { continue };
                if v.get("type").and_then(Value::as_str) == Some("hello") {
                    // The same as the 101 response says, for a proxy that drops its headers.
                    note_hub(hub, v.get("version").and_then(Value::as_str), v.get("protocol").and_then(Value::as_u64));
                }
                if !on(frame) { let _ = ws.close(None).await; return Ok(true); }
            }
            Message::Close(c) => {
                if c.as_ref().map(|c| u16::from(c.code)) == Some(4001) { return Err(Fail::Unauthorized); }
                return Err(Fail::Other(format!("closed by hub: {}", c.map(|c| c.reason.to_string()).unwrap_or_default())));
            }
            _ => {}
        }
    }
}

/// A line about the stream itself (not an event). Readable output carries it on stdout, where whoever reads the events
/// sees it; JSON lines stay events only, so it goes to stderr there.
pub(crate) fn note(text_mode: bool, line: &str) {
    if text_mode { let _ = crate::emit(line); } else { eprintln!("{line}"); }
}

/// Keep a stream going across reconnects. `on` gets (seq, event) for new matching events and returns
/// false to stop. Returns Ok(true) when `on` stopped it, Ok(false) at the deadline.
pub(crate) async fn follow(hub: &Hub, run: &crate::Run, deadline: Option<Instant>, mut on: impl FnMut(u64, &Value) -> bool) -> Result<bool, Fail> {
    let (mut since, cutoff) = match run.since {
        Some(s) => s.resolve(now_ms()),
        None => (run.state.as_deref().and_then(read_state).unwrap_or(NOW), None),
    };
    // --last N: replay everything the hub kept, hold the matching events back until the replay is complete, then print
    // the newest N (after saying how many older ones are left out) and carry on live. A saved --state position wins.
    let last_n = run.last.filter(|_| run.since.is_none() && run.state.as_deref().and_then(read_state).is_none());
    if last_n.is_some() { since = 0; }
    let mut pending: Vec<(u64, Value)> = Vec::new();
    let mut buffering = last_n.is_some();
    let mut warned_at = false;
    let mut backoff = 1u64;
    let mut warned_gap = false;
    loop {
        let (mut stop, mut again) = (false, false);
        let start = since; // where this connection's replay began
        let res = session(hub, since, deadline, &mut |f| {
            match f {
                Frame::Hello { last, first, more, .. } => {
                    backoff = 1;
                    // Hello comes after the replay, so compare with where the replay began. (A `wait`
                    // that gets its events during the replay stops before hello and can't warn.)
                    if start != NOW && start > 0 && first > start + 1 && !warned_gap {
                        eprintln!("gh-live: events {}..{} were dropped from the hub before we read them (it keeps the last 1000)", start + 1, first - 1);
                        warned_gap = true;
                    }
                    if since == NOW { since = last; }
                    else if since > last { eprintln!("gh-live: the hub's log restarted (at {last}, we were at {since}); reading it from the start"); since = 0; pending.clear(); again = true; return false; }
                    else if more { again = true; return false; } // replay was capped: fetch the rest
                    else { since = since.max(last); } // seen everything visible up to `last`
                    if buffering && !more {
                        buffering = false;
                        let (n, total) = (last_n.unwrap_or(0), pending.len());
                        if total > n {
                            note(run.filter.text, &format!("gh-live: showing the last {n} of {total} matching events (--last {total} shows all, or --since=-2h by age)"));
                        }
                        for (seq, ev) in pending.drain(total.saturating_sub(n)..) {
                            if !on(seq, &ev) { stop = true; return false; }
                        }
                        pending.clear();
                    }
                }
                Frame::Event(seq, ev, at) => {
                    if since != NOW && seq <= since { return true; }
                    since = seq;
                    if let Some(c) = cutoff {
                        match at {
                            Some(t) if t < c => return true, // older than --since
                            Some(_) => {}
                            None if !warned_at => { eprintln!("{NO_TIMES}"); warned_at = true; }
                            None => {}
                        }
                    }
                    if buffering { if run.filter.matches(&ev) { pending.push((seq, ev)); } return true; }
                    if run.filter.matches(&ev) && !on(seq, &ev) { stop = true; return false; }
                }
            }
            true
        })
        .await;
        match res {
            Ok(true) if again => continue,
            Ok(true) => return Ok(stop),
            Ok(false) => return Ok(false),
            Err(Fail::Unauthorized) => return Err(Fail::Unauthorized),
            Err(Fail::Other(e)) => {
                if deadline.is_some_and(|d| Instant::now() >= d) { return Ok(false); }
                eprintln!("gh-live: {e}; reconnecting in {backoff}s");
                sleep(Duration::from_secs(backoff)).await;
                backoff = (backoff * 2).min(60);
            }
        }
    }
}

// ---- the hub's version (P1: upgrade the hub first) ---------------------------------------------------------

/// How the hub's version stands to this CLI's, when it calls for an update.
#[derive(Debug, PartialEq)]
enum Skew {
    /// Too old for this CLI: a lower protocol, or older than `OLDEST_HUB`.
    HubOlder,
    /// Newer than this CLI. It still serves this one; this one should catch up.
    HubNewer,
}

/// None when nothing needs doing: the hub runs this version, or an older one this CLI works with, or reports a
/// version that isn't one.
fn skew(hub: &str, protocol: Option<u64>, ours: &str) -> Option<Skew> {
    use std::cmp::Ordering::{Greater, Less};
    let against_ours = compare_versions(hub, ours)?;
    let protocol = protocol.unwrap_or(1);
    if protocol < PROTOCOL || compare_versions(hub, OLDEST_HUB) == Some(Less) {
        Some(Skew::HubOlder)
    } else if protocol > PROTOCOL || against_ours == Greater {
        Some(Skew::HubNewer)
    } else {
        None
    }
}

/// The line for a hub at `base` that reports `version`, when it calls for an update.
fn hub_line(base: &str, version: &str, protocol: Option<u64>, ours: &str, update_cli: impl FnOnce() -> String) -> Option<String> {
    let skew = skew(version, protocol, ours)?;
    let speaks = |p: u64| if protocol.unwrap_or(1) == PROTOCOL { String::new() } else { format!(" (protocol {p})") };
    let both = format!("the hub at {base} runs gh-live {version}{}; this is {ours}{}", speaks(protocol.unwrap_or(1)), speaks(PROTOCOL));
    Some(match skew {
        Skew::HubOlder => format!("gh-live: {both}. Update the hub: gh-live setup --deploy"),
        Skew::HubNewer => format!("gh-live: {both}. Update this CLI: {}", update_cli()),
    })
}

/// Says on stderr, at most once per run, when the hub's version calls for an update: the hub's, when it is too old
/// for this CLI; this CLI's, when the hub is newer. Nothing when the hub reports no version (older hubs).
fn note_hub(hub: &Hub, version: Option<&str>, protocol: Option<u64>) {
    static NOTED: AtomicBool = AtomicBool::new(false);
    let Some(version) = version.map(str::trim).filter(|v| !v.is_empty()) else { return };
    if NOTED.load(Ordering::Relaxed) {
        return;
    }
    if let Some(line) = hub_line(&hub.base, version, protocol, VERSION, crate::update_command) {
        NOTED.store(true, Ordering::Relaxed);
        eprintln!("{line}");
    }
}

/// `a` against `b` as npm orders versions (`1.2.10` > `1.2.9` > `1.2.9-beta.10` > `1.2.9-beta.2`); None when either
/// isn't a version.
fn compare_versions(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering::{Equal, Greater, Less};
    fn parse(v: &str) -> Option<(Vec<u64>, Vec<&str>)> {
        let v = v.trim();
        let v = v.strip_prefix('v').unwrap_or(v);
        let v = v.split_once('+').map_or(v, |(head, _)| head);
        let (core, pre) = match v.split_once('-') {
            Some((core, pre)) => (core, pre.split('.').collect::<Vec<_>>()),
            None => (v, Vec::new()),
        };
        let core = core.split('.').map(|part| part.parse::<u64>().ok()).collect::<Option<Vec<_>>>()?;
        (pre.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))).then_some((core, pre))
    }
    let ((x, xp), (y, yp)) = (parse(a)?, parse(b)?);
    for i in 0..x.len().max(y.len()) {
        match x.get(i).unwrap_or(&0).cmp(y.get(i).unwrap_or(&0)) {
            Equal => {}
            other => return Some(other),
        }
    }
    match (xp.is_empty(), yp.is_empty()) {
        (true, true) => return Some(Equal),
        (true, false) => return Some(Greater),
        (false, true) => return Some(Less),
        _ => {}
    }
    for i in 0..xp.len().max(yp.len()) {
        let (Some(p), Some(q)) = (xp.get(i), yp.get(i)) else { return Some(xp.len().cmp(&yp.len())) };
        let order = match (p.parse::<u64>(), q.parse::<u64>()) {
            (Ok(p), Ok(q)) => p.cmp(&q),
            (Ok(_), Err(_)) => Less,
            (Err(_), Ok(_)) => Greater,
            _ => p.cmp(q),
        };
        if order != Equal {
            return Some(order);
        }
    }
    Some(Equal)
}

/// What `--since` takes: an event number, how long ago (`30m`, `-30m`, `2h`, `1d`, `1w`), or a time
/// (`2026-12-12`, `2026-12-12T09:30:00Z`, UTC when no offset is given for a bare date).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Since {
    Seq(u64),
    /// Seconds before now.
    Ago(u64),
    /// Unix milliseconds.
    At(u64),
}

/// Said once when a time-based `--since` meets a hub that does not send event times: it shows everything it kept.
pub(crate) const NO_TIMES: &str = "gh-live: this hub does not send event times yet, so --since TIME shows everything it kept (redeploy it: gh-live setup --deploy)";

const SINCE_HELP: &str = "expected an event number (1480), how long ago (30m, 2h, 1d) or a time (2026-12-12 or 2026-12-12T09:30:00Z)";

impl std::str::FromStr for Since {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let t = s.trim();
        if let Ok(n) = t.parse::<u64>() { return Ok(Since::Seq(n)); }
        // "-30m" and "30m" both mean 30 minutes ago.
        let d = t.strip_prefix('-').unwrap_or(t);
        let split = d.find(|c: char| !c.is_ascii_digit()).unwrap_or(d.len());
        if split > 0 && split < d.len() {
            let (num, unit) = d.split_at(split);
            let mult = match unit { "s" => Some(1u64), "m" | "min" => Some(60), "h" => Some(3600), "d" => Some(86_400), "w" => Some(604_800), _ => None };
            if let (Some(m), Ok(n)) = (mult, num.parse::<u64>()) {
                return n.checked_mul(m).map(Since::Ago).ok_or_else(|| format!("{t:?} is too long ago; {SINCE_HELP}"));
            }
        }
        let full = if t.len() == 10 && t.as_bytes()[4] == b'-' { format!("{t}T00:00:00Z") } else { t.to_string() };
        match crate::render::time::parse_rfc3339(&full) {
            Some(secs) if secs >= 0 => Ok(Since::At(secs as u64 * 1000)),
            _ => Err(SINCE_HELP.to_string()),
        }
    }
}

impl Since {
    /// (the seq to ask the hub for, the oldest time to show). A time or an age asks for everything the hub kept
    /// and drops older events here, since the hub numbers events but does not search by time.
    pub(crate) fn resolve(self, now_ms: u64) -> (u64, Option<u64>) {
        match self {
            Since::Seq(n) => (n, None),
            Since::Ago(secs) => (0, Some(now_ms.saturating_sub(secs.saturating_mul(1000)))),
            Since::At(ms) => (0, Some(ms)),
        }
    }
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_urls() {
        assert_eq!(stream_url("https://hooks.example.com"), "wss://hooks.example.com/github/stream");
        assert_eq!(stream_url("hooks.example.com/"), "wss://hooks.example.com/github/stream");
        assert_eq!(stream_url("wss://hooks.example.com/github/stream"), "wss://hooks.example.com/github/stream");
        assert_eq!(stream_url("https://hooks.example.com/mcp"), "wss://hooks.example.com/github/stream");
        assert_eq!(stream_url("http://localhost:8787"), "ws://localhost:8787/github/stream");
        assert_eq!(stream_url("localhost:8787"), "ws://localhost:8787/github/stream");
    }

    #[test]
    fn base_urls() {
        assert_eq!(base_url("https://hooks.example.com"), "https://hooks.example.com");
        assert_eq!(base_url("hooks.example.com/"), "https://hooks.example.com");
        assert_eq!(base_url("wss://hooks.example.com/github/stream"), "https://hooks.example.com");
        assert_eq!(base_url("https://hooks.example.com/mcp"), "https://hooks.example.com");
        assert_eq!(base_url("http://localhost:8787"), "http://localhost:8787");
        assert_eq!(base_url("ws://127.0.0.1:8787/github/stream"), "http://127.0.0.1:8787");
        assert_eq!(base_url("localhost:8787"), "http://localhost:8787");
    }

    #[test]
    fn hub_debug_hides_the_key() {
        let hub = Hub { stream: "wss://h/github/stream".into(), base: "https://h".into(), key: Some("sekrit-key-123".into()) };
        let shown = format!("{hub:?} {hub:#?}");
        assert!(!shown.contains("sekrit-key-123"), "{shown}");
        assert!(shown.contains("redacted"));
        let none = format!("{:?}", Hub { stream: String::new(), base: String::new(), key: None });
        assert!(none.contains("None"));
    }

    #[test]
    fn first_frames() {
        assert_eq!(first_frame(5, false, None), r#"{"since":5,"all":true}"#);
        assert_eq!(first_frame(5, false, Some("k")), r#"{"since":5,"all":true,"auth":"k"}"#);
        assert_eq!(first_frame(NOW, true, Some("k")), format!(r#"{{"since":{NOW},"all":true,"auth":"k","touch":true}}"#));
    }

    #[test]
    fn since_takes_a_seq_an_age_or_a_time() {
        let p = |s: &str| s.parse::<Since>();
        assert_eq!(p("1480"), Ok(Since::Seq(1480)));
        assert_eq!(p("0"), Ok(Since::Seq(0)));
        assert_eq!(p("-30m"), Ok(Since::Ago(1800)));
        assert_eq!(p("30m"), Ok(Since::Ago(1800)));
        assert_eq!(p("2h"), Ok(Since::Ago(7200)));
        assert_eq!(p("1d"), Ok(Since::Ago(86_400)));
        assert_eq!(p("1w"), Ok(Since::Ago(604_800)));
        assert_eq!(p("90s"), Ok(Since::Ago(90)));
        assert_eq!(p("2026-12-12"), Ok(Since::At(1_797_033_600_000)));
        assert_eq!(p("2026-12-12T09:30:00Z"), Ok(Since::At(1_797_067_800_000)));
        assert_eq!(p("2026-12-12T18:30:00+09:00"), Ok(Since::At(1_797_067_800_000)));
        for bad in ["", "m", "-", "30x", "30 m", "yesterday", "2026-13-01", "99999999999999999999h"] { assert!(p(bad).is_err(), "{bad:?}"); }
        assert_eq!(Since::Seq(7).resolve(1_000_000), (7, None));
        assert_eq!(Since::Ago(1800).resolve(10_000_000), (0, Some(8_200_000)));
        assert_eq!(Since::Ago(1800).resolve(5), (0, Some(0)));
        assert_eq!(Since::At(42).resolve(1), (0, Some(42)));
    }

    #[test]
    fn frames_decode_with_and_without_an_epoch() {
        let hello = |v: Value| match decode(&v) {
            Some(Frame::Hello { first, last, more, epoch }) => (first, last, more, epoch),
            _ => panic!("not a hello: {v}"),
        };
        assert_eq!(hello(json!({"type":"hello","first":3,"last":9,"more":true,"epoch":"e1"})), (3, 9, true, Some("e1".into())));
        assert_eq!(hello(json!({"type":"hello","first":3,"last":9,"more":false})), (3, 9, false, None)); // an older hub
        assert_eq!(hello(json!({"type":"hello"})), (0, 0, false, None));
        assert!(matches!(decode(&json!({"type":"event","seq":4,"event":{"kind":"touch"}})), Some(Frame::Event(4, e, None)) if e["kind"] == "touch"));
        assert!(matches!(decode(&json!({"type":"event","seq":4,"at":1700000000000u64,"event":{}})), Some(Frame::Event(4, _, Some(1700000000000)))));
        assert!(decode(&json!({"type":"event","seq":4})).is_none());
        assert!(decode(&json!({"type":"event","event":{}})).is_none());
        assert!(decode(&json!({"type":"other"})).is_none());
        assert!(decode(&json!("pong")).is_none());
    }

    #[test]
    fn owners_are_lowercased_and_errors_are_empty() {
        assert_eq!(owners_of(&json!({"apps": [{"owner": "SnoMiao", "id": 1, "slug": "x"}, {"owner": "snolab"}, {"id": 3}]})), ["snomiao", "snolab"]);
        assert!(owners_of(&json!({})).is_empty());
        assert!(owners_of(&json!({"apps": "no"})).is_empty());
        assert!(owners_of(&json!([1, 2])).is_empty());
    }

    #[test]
    fn versions_compare_as_npm_orders_them() {
        use std::cmp::Ordering::*;
        assert_eq!(compare_versions("0.4.10", "0.4.9"), Some(Greater));
        assert_eq!(compare_versions("v1.0.0", "1.0.0"), Some(Equal));
        assert_eq!(compare_versions("1.0", "1.0.0"), Some(Equal));
        assert_eq!(compare_versions("1.0.0", "1.0.0-beta.1"), Some(Greater));
        assert_eq!(compare_versions("1.0.0-beta.2", "1.0.0-beta.10"), Some(Less));
        assert_eq!(compare_versions("1.0.0-alpha", "1.0.0-alpha.1"), Some(Less));
        assert_eq!(compare_versions("1.0.0-1", "1.0.0-alpha"), Some(Less));
        assert_eq!(compare_versions("1.2.3+build.5", "1.2.3"), Some(Equal));
        for bad in ["", "dev", "1..2", "1.0.0-", "latest", "1.x"] {
            assert_eq!(compare_versions(bad, "1.0.0"), None, "{bad:?}");
        }
    }

    #[test]
    fn the_hub_s_version_calls_for_an_update_only_when_it_matters() {
        let ours = "0.4.0";
        assert_eq!(skew("0.4.0", Some(1), ours), None, "the same");
        assert_eq!(skew("0.3.0", None, ours), None, "older, but it speaks this protocol");
        assert_eq!(skew("0.4.1", Some(1), ours), Some(Skew::HubNewer));
        assert_eq!(skew("0.4.0", Some(PROTOCOL + 1), ours), Some(Skew::HubNewer), "a newer protocol");
        assert_eq!(skew("0.4.0", Some(PROTOCOL - 1), ours), Some(Skew::HubOlder), "an older protocol");
        assert_eq!(skew("0.0.9", Some(1), ours), Some(Skew::HubOlder), "older than OLDEST_HUB");
        assert_eq!(skew("dev", Some(1), ours), None, "not a version");

        let cli = || "cargo install gh-live".to_string();
        assert_eq!(hub_line("https://h.example", "0.4.0", Some(1), ours, cli), None);
        assert_eq!(
            hub_line("https://h.example", "0.5.0", Some(1), ours, cli).as_deref(),
            Some("gh-live: the hub at https://h.example runs gh-live 0.5.0; this is 0.4.0. Update this CLI: cargo install gh-live")
        );
        assert_eq!(
            hub_line("https://h.example", "0.0.9", None, ours, || unreachable!()).as_deref(),
            Some("gh-live: the hub at https://h.example runs gh-live 0.0.9; this is 0.4.0. Update the hub: gh-live setup --deploy")
        );
        assert_eq!(
            hub_line("https://h.example", "0.4.0", Some(0), ours, || unreachable!()).as_deref(),
            Some("gh-live: the hub at https://h.example runs gh-live 0.4.0 (protocol 0); this is 0.4.0 (protocol 1). Update the hub: gh-live setup --deploy")
        );
    }
}
