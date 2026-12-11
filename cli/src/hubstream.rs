//! Hub stream client: hub URL and key lookup, the WebSocket session and the reconnecting `follow` loop.
//!
//! Lane A (skeleton). This is `main.rs` code moved here without behaviour changes, plus: `Hub.base`
//! (the `https://host` the REST side of the hub lives at), `Frame::Hello.epoch` (parsed, ignored if absent),
//! `config_owners()`, `first_frame()` and `session_with()` (a `session` that can ask for `touch` events).
//! The hub key must never be printed: `Hub` has a redacting `Debug` and no error text may contain it.

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::time::{sleep, timeout_at, Instant};
use tokio_tungstenite::tungstenite::Message;

/// `since` that asks the hub for no replay: "start from now".
pub(crate) const NOW: u64 = 9_007_199_254_740_991;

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
    Event(u64, Value),
    /// `epoch` is None on a hub that does not send one yet.
    Hello { last: u64, first: u64, more: bool, epoch: Option<String> },
}

/// A hub frame as a `Frame`: `event` needs `seq` and `event`; `hello` fields default to 0/false and `epoch` to None
/// (an older hub sends none). Anything else (pong, unknown types) is None.
fn decode(v: &Value) -> Option<Frame> {
    match v.get("type").and_then(Value::as_str)? {
        "event" => Some(Frame::Event(v.get("seq").and_then(Value::as_u64)?, v.get("event")?.clone())),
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
    let connect = tokio_tungstenite::connect_async(hub.stream.as_str());
    let (mut ws, _) = match deadline {
        Some(d) => match timeout_at(d, connect).await { Ok(r) => r, Err(_) => return Ok(false) },
        None => connect.await,
    }
    .map_err(|e| Fail::Other(format!("connect {}: {e}", hub.stream)))?;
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

/// Keep a stream going across reconnects. `on` gets (seq, event) for new matching events and returns
/// false to stop. Returns Ok(true) when `on` stopped it, Ok(false) at the deadline.
pub(crate) async fn follow(hub: &Hub, run: &crate::Run, deadline: Option<Instant>, mut on: impl FnMut(u64, &Value) -> bool) -> Result<bool, Fail> {
    let mut since = run.since.or_else(|| run.state.as_deref().and_then(read_state)).unwrap_or(NOW);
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
                    else if since > last { eprintln!("gh-live: the hub's log restarted (at {last}, we were at {since}); reading it from the start"); since = 0; again = true; return false; }
                    else if more { again = true; return false; } // replay was capped: fetch the rest
                    else { since = since.max(last); } // seen everything visible up to `last`
                }
                Frame::Event(seq, ev) => {
                    if since != NOW && seq <= since { return true; }
                    since = seq;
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
    fn frames_decode_with_and_without_an_epoch() {
        let hello = |v: Value| match decode(&v) {
            Some(Frame::Hello { first, last, more, epoch }) => (first, last, more, epoch),
            _ => panic!("not a hello: {v}"),
        };
        assert_eq!(hello(json!({"type":"hello","first":3,"last":9,"more":true,"epoch":"e1"})), (3, 9, true, Some("e1".into())));
        assert_eq!(hello(json!({"type":"hello","first":3,"last":9,"more":false})), (3, 9, false, None)); // an older hub
        assert_eq!(hello(json!({"type":"hello"})), (0, 0, false, None));
        assert!(matches!(decode(&json!({"type":"event","seq":4,"event":{"kind":"touch"}})), Some(Frame::Event(4, e)) if e["kind"] == "touch"));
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
}
