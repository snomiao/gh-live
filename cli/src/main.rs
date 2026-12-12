//! gh-live (formerly ghwh): GitHub webhook events from your gh-live hub, one JSON object per line.
//!
//! The hub (a Cloudflare Worker, see the repo README) stores each event with an increasing `seq` and
//! serves them over a WebSocket at `<hub>/github/stream`:
//!   → {"auth": KEY, "since": SEQ, "all": true}      (no "auth": public repos only, if the hub allows it)
//!   ← {"type":"event","seq":N,"event":{…}}           replayed after SEQ, then live
//!   ← {"type":"hello","last":N,"first":M,"more":bool}  after the replay; more = replay was capped,
//!                                                    first = oldest seq the hub still keeps
//! `--state FILE` keeps the last seq handled, so an agent calling `gh-live wait --state …` in a loop gets
//! every event exactly once.
//!
//! Versions: the CLI sends `User-Agent: gh-live/<version>`; the hub answers with its version and protocol in
//! the 101 response (`x-gh-live-version`, `x-gh-live-protocol`) and in hello. Older hubs send neither.

mod js_fallback;
// Update notices and `gh-live upgrade` (README "Updates"): the rustify updates template v5, copied unchanged.
// Unused here: `TEMPLATE`, which names the template version the file was copied from.
#[allow(dead_code)]
#[rustfmt::skip]
mod update_check;

use clap::{Args, Parser, Subcommand};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::time::{sleep, timeout_at, Instant};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{header::USER_AGENT, HeaderValue};
use tokio_tungstenite::tungstenite::Message;

/// `since` that asks the hub for no replay: "start from now".
const NOW: u64 = 9_007_199_254_740_991;
const KINDS: [&str; 8] = ["pr", "issue", "comment", "review", "check", "push", "ping", "install"];

/// This CLI's version: cli/Cargo.toml's, which the release tag must match (release.yml).
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The stream protocol this CLI speaks (docs/protocol.md). The hub says its own; raise both whenever behaviour on
/// the wire changes. A hub that reports a version but no protocol speaks 1.
const PROTOCOL: u64 = 1;
/// The oldest hub this CLI works with: every gh-live (and ghwh) hub so far. Raise it when the CLI comes to need
/// something older hubs lack: they are then asked to update. Upgrade the hub first; it serves older CLIs.
const OLDEST_HUB: &str = "0.1.0";

#[derive(Parser)]
#[command(version, about = "GitHub webhook events from your gh-live hub, one JSON object per line.",
  after_help = "Hub and key: $GH_LIVE_URL / $GH_LIVE_KEY, else ~/.config/gh-live/config.json (written by `gh-live setup`).\n\
The old names still work: the ghwh command, $GHWH_URL / $GHWH_KEY and ~/.config/ghwh/config.json.\n\
Without a key you only see public repos' events, if the hub serves them.\n\
Exit codes: 0 ok, 1 error, 2 unauthorized, 124 `wait` timed out, 141 stdout closed (the reader exited).\n\n\
Agent loop:  gh-live wait --state ~/.gh-live/my-agent --repo owner/name -t 600\n\
Agent pipe:  gh-live watch https://github.com/owner/name | ay send . --stdin --lines\n\
Update:      gh-live upgrade [--check] [--to <version>]   (GH_LIVE_UPDATES=off: no update notices)")]
struct Cli {
    /// Hub URL, e.g. https://hooks.example.com (overrides $GH_LIVE_URL and the config file).
    #[arg(long, global = true)]
    url: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print matching events as they arrive, forever (reconnects on its own).
    Tail(Run),
    /// `tail` for the given repos, one readable line per event (default all kinds but ping).
    ///
    /// REPO is owner/name, owner/*, owner, https://github.com/owner/name[/…] or git@github.com:owner/name.git.
    /// Each line is `[seq] repo#number kind action … url`; pass --json for JSON lines instead.
    Watch {
        /// Repos to watch (at least one).
        #[arg(required = true, value_name = "REPO", value_parser = repo_ref)]
        repos: Vec<String>,
        #[command(flatten)]
        run: Run,
        /// JSON lines (like `tail`) instead of readable lines.
        #[arg(long, conflicts_with = "text")]
        json: bool,
    },
    /// Block until COUNT matching events arrive, print them, exit. For agents without a streaming tool.
    Wait {
        #[command(flatten)]
        run: Run,
        /// How many events to wait for.
        #[arg(long, short = 'n', default_value_t = 1)]
        count: usize,
        /// Give up after this many seconds (exit 124).
        #[arg(long, short = 't', default_value_t = 300)]
        timeout: u64,
    },
    /// Print the stored events (oldest first) and exit.
    List {
        #[command(flatten)]
        filter: Filter,
        /// Only events after this seq.
        #[arg(long, default_value_t = 0)]
        since: u64,
        /// At most this many (the newest).
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Show which hub and key are in use, and whether the stream answers.
    Status,
    /// Deploy a hub and hook repos, interactively (runs the npm package: bunx gh-live setup).
    Setup {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Update gh-live with the package manager that installed it (bun, npm or pnpm).
    ///
    /// A copy from cargo or the GitHub CLI extension is left alone: it says the command that updates it.
    Upgrade {
        /// Only say whether there is a newer version.
        #[arg(long)]
        check: bool,
        /// A version or an npm dist-tag instead of the latest.
        #[arg(long, value_name = "VERSION")]
        to: Option<String>,
    },
}

#[derive(Args, Clone)]
struct Run {
    #[command(flatten)]
    filter: Filter,
    /// Start after this seq (0 = everything the hub still keeps). Default: from now, or from --state.
    #[arg(long)]
    since: Option<u64>,
    /// File holding the last handled seq; read at start, updated after every printed event.
    #[arg(long)]
    state: Option<PathBuf>,
}

#[derive(Args, Clone, Default)]
struct Filter {
    /// owner/name, owner/*, owner, or a GitHub URL (repeatable).
    #[arg(long, short = 'r', value_parser = repo_ref)]
    repo: Vec<String>,
    /// pr, issue, comment, review, check, push, ping, install (repeatable; default all but ping).
    #[arg(long, short = 'k', value_parser = clap::builder::PossibleValuesParser::new(KINDS))]
    kind: Vec<String>,
    /// e.g. opened, closed, synchronize, created, submitted, completed, pushed (repeatable).
    #[arg(long, short = 'a')]
    action: Vec<String>,
    /// One readable line per event instead of JSON.
    #[arg(long)]
    text: bool,
}

impl Filter {
    fn matches(&self, ev: &Value) -> bool {
        let s = |k: &str| ev.get(k).and_then(Value::as_str).unwrap_or("");
        let kind = s("kind");
        let kind_ok = if self.kind.is_empty() { kind != "ping" } else { self.kind.iter().any(|k| k == kind) };
        let repo = s("repo").to_ascii_lowercase();
        let repo_ok = self.repo.is_empty()
            || self.repo.iter().any(|r| {
                let r = r.to_ascii_lowercase();
                match r.strip_suffix("/*") { Some(owner) => repo.starts_with(&format!("{owner}/")), None => r == repo }
            });
        let action_ok = self.action.is_empty() || self.action.iter().any(|a| a == s("action"));
        kind_ok && repo_ok && action_ok
    }

    fn render(&self, seq: u64, ev: &Value) -> String {
        if !self.text {
            let mut o = serde_json::Map::new();
            o.insert("seq".into(), seq.into());
            if let Some(m) = ev.as_object() { o.extend(m.clone()); }
            return Value::Object(o).to_string();
        }
        let s = |k: &str| ev.get(k).and_then(Value::as_str).unwrap_or("");
        let n = ev.get("number").and_then(Value::as_u64).map(|n| format!("#{n}")).unwrap_or_default();
        let short = |v: &str| v.chars().take(7).collect::<String>();
        let one_line = |v: &str, max: usize| {
            let l = v.lines().next().unwrap_or("");
            if l.chars().count() > max { format!("{}…", l.chars().take(max).collect::<String>()) } else { l.to_string() }
        };
        let (repo, author, url) = (s("repo"), s("author"), s("url"));
        let what = match s("kind") {
            "pr" if s("action") == "closed" && ev.get("merged").and_then(Value::as_bool) == Some(true) => {
                format!("{repo}{n} pr merged {:?} by {author}", s("title"))
            }
            "pr" | "issue" => {
                let label = if s("label").is_empty() { String::new() } else { format!(" [{}]", s("label")) };
                format!("{repo}{n} {} {}{label} {:?} by {author}", s("kind"), s("action"), s("title"))
            }
            "comment" => format!("{repo}{n} comment by {author}: {:?}", one_line(s("body"), 80)),
            "review" => format!("{repo}{n} review {} by {author}", s("state")),
            "check" => {
                let prs: Vec<String> = ev.get("prs").and_then(Value::as_array).map(|a| a.iter().map(|p| format!("#{p}")).collect()).unwrap_or_default();
                format!("{repo} check {:?} {} on {}@{}{}", s("name"), s("conclusion"), s("branch"), short(s("sha")),
                    if prs.is_empty() { String::new() } else { format!(" ({})", prs.join(" ")) })
            }
            "push" => format!("{repo} push {}@{} {:?} by {author}", s("branch"), short(s("sha")), s("message")),
            "ping" => format!("{repo} ping (hook {})", ev.get("hookId").unwrap_or(&Value::Null)),
            "install" => {
                let count = ev.get("count").and_then(Value::as_u64).unwrap_or(0);
                let scope = if s("selection") == "all" { "all repos".to_string() } else { format!("{count} repo{}", if count == 1 { "" } else { "s" }) };
                format!("{repo} app {} {} ({scope}) by {}", s("app"), s("action"), s("sender"))
            }
            k => format!("{repo}{n} {k} {}", s("action")),
        };
        if url.is_empty() { format!("[{seq}] {what}") } else { format!("[{seq}] {what} {url}") }
    }
}

/// A repo reference as typed or pasted → lowercase `owner/name` or `owner/*`.
/// Accepts owner/name, owner/*, owner, [https://][www.]github.com/owner/name[.git][/extra/path],
/// git@github.com:owner/name.git and ssh://git@github.com/owner/name.git.
fn repo_ref(input: &str) -> Result<String, String> {
    let bad = |why: &str| format!("{input:?}: {why} (expected owner/name, owner/*, owner, or a github.com URL)");
    let s = input.trim();
    let is_github = |host: &str| {
        let host = host.rsplit('@').next().unwrap_or("").to_ascii_lowercase(); // drop `git@`
        host == "github.com" || host == "www.github.com"
    };
    // (path after the host, whether it came from a URL)
    let (path, is_url) = if let Some((host, path)) = s.strip_prefix("git@").and_then(|_| s.split_once(':')) {
        if !is_github(host) { return Err(bad("not a github.com remote")); }
        (path, true)
    } else if let Some((scheme, rest)) = s.split_once("://") {
        if !["http", "https", "ssh", "git"].contains(&scheme.to_ascii_lowercase().as_str()) { return Err(bad("unsupported URL scheme")); }
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        if !is_github(host) { return Err(bad("not a github.com URL")); }
        (path, true)
    } else {
        match s.split_once('/') {
            Some((host, path)) if is_github(host) => (path, true), // github.com/owner/name
            _ => (s, false),
        }
    };
    let mut parts = path.split(['/', '?', '#']).filter(|p| !p.is_empty());
    let owner = parts.next().ok_or_else(|| bad("no owner"))?;
    let name = parts.next().unwrap_or("*");
    let name = name.strip_suffix(".git").unwrap_or(name);
    let owner_ok = owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    let name_ok = name == "*" || (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)));
    if !owner_ok { return Err(bad("bad owner")); }
    if !name_ok { return Err(bad("bad repo name")); }
    // Bare `owner/name/extra` is a typo rather than a URL path; only URLs may carry extra path.
    if !is_url && parts.next().is_some() { return Err(bad("too many path segments")); }
    Ok(format!("{owner}/{name}").to_ascii_lowercase())
}

#[derive(Debug)]
enum Fail { Unauthorized, Other(String) }

/// Hub stream URL and key: flag / env first, then the config file `gh-live setup` writes.
struct Hub { stream: String, key: Option<String> }

impl Hub {
    /// The hub as people write it: wss://host/github/stream → https://host.
    fn base(&self) -> String {
        let s = self.stream.trim_end_matches("/github/stream");
        match s.split_once("://") {
            Some(("wss", rest)) => format!("https://{rest}"),
            Some(("ws", rest)) => format!("http://{rest}"),
            _ => s.to_string(),
        }
    }
}

/// `GH_LIVE_<name>`, else the old `GHWH_<name>` (gh-live was called ghwh), ignoring empty values.
fn env(name: &str) -> Option<String> {
    [format!("GH_LIVE_{name}"), format!("GHWH_{name}")].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
}

/// $GH_LIVE_CONFIG, else gh-live/config.json under $XDG_CONFIG_HOME or ~/.config, else the old ghwh/config.json there
/// if only that one exists. Same lookup as setup/lib.ts.
fn config_path() -> Option<PathBuf> {
    if let Some(p) = env("CONFIG") { return Some(PathBuf::from(p)); }
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).or_else(|| {
        std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(|h| PathBuf::from(h).join(".config"))
    })?;
    let new = base.join("gh-live").join("config.json");
    let old = base.join("ghwh").join("config.json");
    Some(if !new.exists() && old.exists() { old } else { new })
}

/// https://host, host, wss://host/github/stream … → wss://host/github/stream
fn stream_url(url: &str) -> String {
    let url = url.trim().trim_end_matches('/');
    let (scheme, rest) = match url.split_once("://") {
        Some(("http", r)) | Some(("ws", r)) => ("ws", r),
        Some((_, r)) => ("wss", r),
        None => if url.starts_with("localhost") || url.starts_with("127.0.0.1") { ("ws", url) } else { ("wss", url) },
    };
    let rest = rest.trim_end_matches("/github/stream").trim_end_matches("/github").trim_end_matches("/mcp");
    format!("{scheme}://{rest}/github/stream")
}

fn hub(flag: Option<String>) -> Result<Hub, String> {
    let file: Option<Value> = config_path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str(&t).ok());
    let from_file = |k: &str| file.as_ref().and_then(|f| f.get(k)).and_then(Value::as_str).map(str::to_string).filter(|v| !v.is_empty());
    let url = flag.or_else(|| env("URL")).or_else(|| from_file("url")).ok_or_else(|| {
        format!("no hub configured: run `bunx gh-live setup`, or set GH_LIVE_URL (and GH_LIVE_KEY){}",
            config_path().map(|p| format!(" — looked in {}", p.display())).unwrap_or_default())
    })?;
    Ok(Hub { stream: stream_url(&url), key: env("KEY").or_else(|| from_file("key")) })
}

fn read_state(p: &Path) -> Option<u64> { std::fs::read_to_string(p).ok()?.trim().parse().ok() }

fn write_state(p: &Path, seq: u64) -> std::io::Result<()> {
    if let Some(dir) = p.parent() { if !dir.as_os_str().is_empty() { std::fs::create_dir_all(dir)?; } }
    let tmp = p.with_extension("tmp");
    std::fs::write(&tmp, format!("{seq}\n"))?;
    std::fs::rename(tmp, p)
}

/// What a connection reports back to the caller.
enum Frame { Event(u64, Value), Hello { last: u64, first: u64, more: bool } }

/// One connection: authenticate, then hand every frame to `on` until it returns false, the socket
/// ends, or `deadline` passes. Returns Ok(true) if `on` asked to stop, Ok(false) at the deadline.
async fn session(hub: &Hub, since: u64, deadline: Option<Instant>, on: &mut dyn FnMut(Frame) -> bool) -> Result<bool, Fail> {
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
    let mut hello = json!({ "since": since, "all": true });
    if let Some(k) = &hub.key { hello["auth"] = k.clone().into(); }
    ws.send(Message::Text(hello.to_string().into())).await.map_err(|e| Fail::Other(format!("send: {e}")))?;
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
                let frame = match v.get("type").and_then(Value::as_str) {
                    Some("event") => match (v.get("seq").and_then(Value::as_u64), v.get("event")) {
                        (Some(s), Some(e)) => Frame::Event(s, e.clone()),
                        _ => continue,
                    },
                    Some("hello") => {
                        // The same as the 101 response says, for a proxy that drops its headers.
                        note_hub(hub, v.get("version").and_then(Value::as_str), v.get("protocol").and_then(Value::as_u64));
                        Frame::Hello {
                            last: v.get("last").and_then(Value::as_u64).unwrap_or(0),
                            first: v.get("first").and_then(Value::as_u64).unwrap_or(0),
                            more: v.get("more").and_then(Value::as_bool).unwrap_or(false),
                        }
                    }
                    _ => continue,
                };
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
async fn follow(hub: &Hub, run: &Run, deadline: Option<Instant>, mut on: impl FnMut(u64, &Value) -> bool) -> Result<bool, Fail> {
    let mut since = run.since.or_else(|| run.state.as_deref().and_then(read_state)).unwrap_or(NOW);
    let mut backoff = 1u64;
    let mut warned_gap = false;
    loop {
        let (mut stop, mut again) = (false, false);
        let start = since; // where this connection's replay began
        let res = session(hub, since, deadline, &mut |f| {
            match f {
                Frame::Hello { last, first, more } => {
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

/// Exit code when stdout's reader went away (128 + SIGPIPE, what a shell reports for a killed writer).
const CLOSED: i32 = 141;

/// Write one line and flush it now. Rust's stdout is line-buffered even when it's a pipe, and the explicit
/// flush makes sure of it, so `gh-live watch … | agent` delivers each event the moment it arrives.
/// Rust ignores SIGPIPE, so a gone reader shows up here as an EPIPE error instead of killing us.
fn emit(line: &str) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{line}")?;
    out.flush()
}

/// Exit code for a failed write to stdout: quiet 141 when the reader exited, else report it.
fn write_failed(e: &std::io::Error) -> i32 {
    if e.kind() == std::io::ErrorKind::BrokenPipe { return CLOSED; }
    eprintln!("gh-live: stdout: {e}");
    1
}

/// `tail` / `watch`: print matching events forever; the state only advances past lines that were written.
async fn stream(hub: &Hub, run: &Run, save: impl Fn(&Option<PathBuf>, u64)) -> Result<i32, Fail> {
    let mut failed: Option<std::io::Error> = None;
    let r = follow(hub, run, None, |seq, ev| match emit(&run.filter.render(seq, ev)) {
        Ok(()) => { save(&run.state, seq); true }
        Err(e) => { failed = Some(e); false }
    });
    let code = tokio::select! {
        r = r => r.map(|_| 0)?,
        _ = tokio::signal::ctrl_c() => 130,
    };
    Ok(failed.as_ref().map_or(code, write_failed))
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let config = updates_config();
    let words: Vec<String> = std::env::args_os().skip(1).map(|word| word.to_string_lossy().into_owned()).collect();
    // First thing: the day's update check, started in the background when it is due; its notice waits for the
    // output. Not for `upgrade`, which checks for itself: its install must not meet one a background check
    // would start. A copy that isn't an npm, bun or pnpm global install gets no check and no notice.
    let mut updates = (!update_check::is_upgrade(&words)).then(|| update_check::start(&config));
    // The npm entry owns setup and the two binary-override variables. A Cargo
    // or GH extension install keeps its existing standalone setup path.
    // A command handed back gets its update notice from the JavaScript (onStart).
    let routed = std::env::var_os("GH_LIVE_DISPATCHED_BINARY").is_some();
    let setup = std::env::args_os().nth(1).is_some_and(|arg| arg == "setup");
    let override_binary = ["GH_LIVE_BINARY", "GHWH_BINARY"].iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()));
    if (setup || (override_binary && !routed)) && js_fallback::package_root().is_some() {
        js_fallback::run("bin/gh-live.mjs");
    }
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            // --help and --version answer too; the notice follows them.
            let _ = e.print();
            notify(updates);
            std::process::exit(e.exit_code());
        }
    };
    if let Cmd::Upgrade { check, to } = &cli.cmd {
        std::process::exit(upgrade(&config, *check, to.as_deref()));
    }
    // A command that streams may run for hours, so its notice comes as soon as there is one, once; the others'
    // follows their output.
    let streams = matches!(cli.cmd, Cmd::Tail(_) | Cmd::Watch { .. } | Cmd::Wait { .. });
    let work = real_main(cli);
    tokio::pin!(work);
    let result = tokio::select! {
        r = &mut work => r,
        () = notice_due(&config), if streams => {
            notify(updates.take());
            work.await
        }
    };
    let code = match result {
        Ok(c) => c,
        Err(Fail::Unauthorized) => { eprintln!("gh-live: unauthorized (check GH_LIVE_KEY or the key in the config file; without a key the hub must serve public events)"); 2 }
        Err(Fail::Other(e)) => { eprintln!("gh-live: {e}"); 1 }
    };
    notify(updates);
    std::process::exit(code);
}

// ---- updates (README "Updates"; rustify docs/updates.md, U1 + U3) -------------------------------------------

/// The update check: for the package gh-live, whichever of its commands ran (`ghwh` is the same program), at level
/// notify, once a day.
fn updates_config() -> update_check::Config<'static> {
    update_check::Config {
        tool: "gh-live",
        package: "gh-live",
        // The release tag must match cli/Cargo.toml (release.yml), and the npm build stamps the same version
        // into package.json: the version the registry is asked about.
        current: VERSION,
        // Absolute, since the check and `upgrade` start in the cache directory.
        root: js_fallback::package_root().map(|root| std::path::absolute(&root).unwrap_or(root)),
        level: update_check::Level::Notify,
        interval: update_check::DAY,
    }
}

/// The update notice, if there is one: on stderr, at a terminal, once per check, after what the command printed.
fn notify(updates: Option<update_check::Updates>) {
    if let Some(updates) = updates {
        let _ = std::io::stdout().flush();
        updates.finish();
    }
}

/// When a command that streams (tail, watch, wait) gives its update notice: once the shared state holds one, looked
/// at 2, 6 and 15 seconds in. By then the check `start` began has answered (its two requests time out after 5
/// seconds each). Only three looks, since each one starts a check where the state can't be written, as every run
/// does there. Never where stderr isn't a terminal, which gets no notice anyway; a later answer waits for the exit.
async fn notice_due(config: &update_check::Config<'_>) {
    if std::io::stderr().is_terminal() {
        let began = Instant::now();
        for seconds in [2, 6, 15] {
            tokio::time::sleep_until(began + Duration::from_secs(seconds)).await;
            if update_check::poll(config).is_some() {
                return;
            }
        }
    }
    std::future::pending::<()>().await
}

/// `gh-live upgrade [--check] [--to <version>]`. An npm copy goes to updates.mjs, which finds the package manager
/// that installed it (or says how a project's copy, npx or bunx is updated). Any other copy is left alone, with the
/// command that updates it.
fn upgrade(config: &update_check::Config, check: bool, to: Option<&str>) -> i32 {
    if config.root.is_some() {
        let mut args = Vec::new();
        if check {
            args.push("--check".to_string());
        }
        if let Some(to) = to {
            args.extend(["--to".to_string(), to.to_string()]);
        }
        return update_check::upgrade(config, &args);
    }
    let exe = std::env::current_exe().unwrap_or_default();
    eprintln!("{}", not_from_npm(origin_of(&exe), &exe, to));
    1
}

/// Where a copy that isn't from npm came from, as best its binary's place tells.
#[derive(Debug, PartialEq, Clone, Copy)]
enum Origin {
    /// `cargo install gh-live`: <CARGO_HOME>/bin/gh-live (~/.cargo/bin by default).
    Cargo,
    /// `gh extension install snomiao/gh-live`: <gh's data directory>/extensions/gh-live/gh-live.
    GhExtension,
    /// A checkout, a binary from the release page, anything else.
    Other,
}

/// `origin` for the running binary, by the path it was started from and by its real path.
fn origin_of(exe: &Path) -> Origin {
    let cargo_home = std::env::var_os("CARGO_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).or_else(|| {
        std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(|home| PathBuf::from(home).join(".cargo"))
    });
    let real = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    match origin(exe, cargo_home.as_deref()) {
        Origin::Other => origin(&real, cargo_home.as_deref()),
        found => found,
    }
}

fn origin(exe: &Path, cargo_home: Option<&Path>) -> Origin {
    let dir = exe.parent();
    let up = dir.and_then(Path::parent);
    let name = |p: Option<&Path>| p.and_then(Path::file_name).map(|n| n.to_string_lossy().to_ascii_lowercase());
    if name(dir).as_deref() == Some("gh-live") && name(up).as_deref() == Some("extensions") {
        return Origin::GhExtension;
    }
    let same = |a: &Path, b: &Path| a == b || std::fs::canonicalize(a).ok().is_some_and(|a| std::fs::canonicalize(b).ok() == Some(a));
    let cargo_bin = cargo_home.is_some_and(|home| dir.is_some_and(|dir| same(dir, &home.join("bin"))));
    if cargo_bin || (name(dir).as_deref() == Some("bin") && name(up).as_deref() == Some(".cargo")) {
        return Origin::Cargo;
    }
    Origin::Other
}

/// What `upgrade` says to a copy that isn't from npm (`upgrade --check` too: only npm installs can be checked).
fn not_from_npm(origin: Origin, exe: &Path, to: Option<&str>) -> String {
    // `--to 1.2.3` (or v1.2.3) carries over; a dist-tag such as `next` means nothing to cargo or gh.
    let version = to.map(|to| to.strip_prefix('v').unwrap_or(to)).filter(|v| v.starts_with(|c: char| c.is_ascii_digit()));
    match origin {
        Origin::Cargo => format!(
            "gh-live upgrade: this gh-live was installed with cargo, which updates it:\n  cargo install gh-live{}",
            version.map(|v| format!(" --version {v}")).unwrap_or_default()
        ),
        Origin::GhExtension => format!(
            "gh-live upgrade: this gh-live is the GitHub CLI extension, which gh updates (add --dry-run to only check):\n  {}",
            match version {
                Some(v) => format!("gh extension remove live && gh extension install snomiao/gh-live --pin v{v}"),
                None => "gh extension upgrade live".to_string(),
            }
        ),
        Origin::Other => format!(
            "gh-live upgrade: this gh-live ({}) is not an npm, cargo or GitHub CLI install, so I leave it alone.\n\
             Update it where it came from. These installs can be updated:\n  \
             npm install -g gh-live@latest\n  cargo install gh-live\n  gh extension install snomiao/gh-live",
            exe.display()
        ),
    }
}

/// How this copy is updated, for the line that says the hub is newer: `gh-live upgrade` for an npm copy (it finds
/// the package manager), else what `upgrade` would say.
fn update_command() -> String {
    if js_fallback::package_root().is_some() {
        return "gh-live upgrade".to_string();
    }
    match origin_of(&std::env::current_exe().unwrap_or_default()) {
        Origin::Cargo => "cargo install gh-live".to_string(),
        Origin::GhExtension => "gh extension upgrade live".to_string(),
        Origin::Other => "gh-live upgrade".to_string(),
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
    if let Some(line) = hub_line(&hub.base(), version, protocol, VERSION, update_command) {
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

/// `gh-live setup` lives in the npm package (it drives wrangler and gh); run it with bunx or npx.
fn setup(args: &[String]) -> i32 {
    let pkg = format!("gh-live@{}", env!("CARGO_PKG_VERSION"));
    for (cmd, pre) in [("bunx", vec![pkg.as_str()]), ("npx", vec!["-y", pkg.as_str()])] {
        match std::process::Command::new(cmd).args(&pre).arg("setup").args(args).status() {
            Ok(s) => return s.code().unwrap_or(1),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => { eprintln!("gh-live: {cmd}: {e}"); return 1; }
        }
    }
    eprintln!("gh-live: setup needs Bun or Node.js (it runs `bunx {pkg} setup`). Install one, or follow the manual guide: https://github.com/snomiao/gh-live/blob/main/docs/manual-setup.md");
    1
}

async fn real_main(cli: Cli) -> Result<i32, Fail> {
    if let Cmd::Setup { args } = &cli.cmd { return Ok(setup(args)); }
    let hub = hub(cli.url).map_err(Fail::Other)?;
    let save = |state: &Option<PathBuf>, seq: u64| {
        if let Some(p) = state { if let Err(e) = write_state(p, seq) { eprintln!("gh-live: state {}: {e}", p.display()); } }
    };
    match cli.cmd {
        Cmd::Setup { .. } | Cmd::Upgrade { .. } => unreachable!(), // setup above, upgrade in main
        Cmd::Tail(run) => stream(&hub, &run, save).await,
        Cmd::Watch { repos, mut run, json } => {
            run.filter.repo.extend(repos);
            run.filter.text = !json;
            stream(&hub, &run, save).await
        }
        Cmd::Wait { run, count, timeout } => {
            let deadline = Instant::now() + Duration::from_secs(timeout);
            let mut n = 0;
            let mut failed = None;
            follow(&hub, &run, Some(deadline), |seq, ev| {
                if let Err(e) = emit(&run.filter.render(seq, ev)) { failed = Some(e); return false; }
                save(&run.state, seq);
                n += 1;
                n < count.max(1)
            })
            .await?;
            if let Some(e) = &failed { return Ok(write_failed(e)); }
            Ok(if n > 0 { 0 } else { 124 })
        }
        Cmd::List { filter, since, limit } => {
            let mut rows: Vec<(u64, Value)> = Vec::new();
            let deadline = Some(Instant::now() + Duration::from_secs(30));
            let mut since = since;
            loop {
                let (mut done, mut reset) = (false, false);
                let ok = session(&hub, since, deadline, &mut |f| match f {
                    Frame::Event(seq, ev) => { since = since.max(seq); if filter.matches(&ev) { rows.push((seq, ev)); } true }
                    Frame::Hello { last, more, .. } => { reset = since > last && rows.is_empty(); done = !more; false }
                })
                .await?;
                if !ok { return Err(Fail::Other("timed out".into())); }
                if reset { since = 0; continue; }
                if done { break; }
            }
            let skip = rows.len().saturating_sub(limit);
            for (seq, ev) in &rows[skip..] { if let Err(e) = emit(&filter.render(*seq, ev)) { return Ok(write_failed(&e)); } }
            Ok(0)
        }
        Cmd::Status => {
            println!("hub:    {}", hub.stream);
            println!("key:    {}", if hub.key.is_some() { "set" } else { "none (public repos only)" });
            if let Some(p) = config_path() { println!("config: {}{}", p.display(), if p.exists() { "" } else { " (missing)" }); }
            let mut last = None;
            let deadline = Some(Instant::now() + Duration::from_secs(15));
            match session(&hub, NOW, deadline, &mut |f| { if let Frame::Hello { last: l, .. } = f { last = Some(l); } false }).await {
                Ok(true) => { println!("stream: ok, last seq {}", last.unwrap_or(0)); Ok(0) }
                Ok(false) => Err(Fail::Other("stream: no answer within 15s".into())),
                Err(e) => Err(e),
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
    fn filters() {
        let ev = json!({"kind": "pr", "action": "opened", "repo": "Acme/App"});
        let f = |repo: &[&str], kind: &[&str]| Filter { repo: repo.iter().map(|s| s.to_string()).collect(), kind: kind.iter().map(|s| s.to_string()).collect(), ..Default::default() };
        assert!(f(&[], &[]).matches(&ev));
        assert!(f(&["acme/*"], &[]).matches(&ev));
        assert!(f(&["acme/app"], &["pr"]).matches(&ev));
        assert!(!f(&["acm/*"], &[]).matches(&ev));
        assert!(!f(&[], &["issue"]).matches(&ev));
        assert!(!f(&[], &[]).matches(&json!({"kind": "ping", "repo": "acme/app"})));
    }

    #[test]
    fn repo_refs() {
        let ok = |s: &str| repo_ref(s).unwrap_or_else(|e| panic!("{e}"));
        for s in [
            "acme/app", "Acme/App", " acme/app ", "acme/app/", "acme/app.git",
            "https://github.com/acme/app", "https://github.com/Acme/App.git", "https://github.com/acme/app/",
            "https://github.com/acme/app/pull/3", "https://github.com/acme/app/issues/7#issuecomment-1",
            "https://github.com/acme/app?tab=readme", "http://www.github.com/acme/app", "github.com/acme/app",
            "HTTPS://GitHub.com/acme/app", "git@github.com:acme/app.git", "git@github.com:Acme/App",
            "ssh://git@github.com/acme/app.git", "git://github.com/acme/app.git",
        ] {
            assert_eq!(ok(s), "acme/app", "{s}");
        }
        assert_eq!(ok("acme/*"), "acme/*");
        assert_eq!(ok("Acme"), "acme/*");
        assert_eq!(ok("https://github.com/acme"), "acme/*");
        assert_eq!(ok("https://github.com/acme/"), "acme/*");
        assert_eq!(ok("acme/my.app_2-x"), "acme/my.app_2-x");
        for s in [
            "", "/", "https://github.com/", "https://gitlab.com/acme/app", "git@gitlab.com:acme/app.git",
            "ftp://github.com/acme/app", "acme/app/pull/3", "ac me/app", "acme/a b", "acme.com/app",
        ] {
            assert!(repo_ref(s).is_err(), "{s:?} should be rejected, got {:?}", repo_ref(s));
        }
    }

    #[test]
    fn watch_parses_repos_and_defaults_to_text() {
        let cli = Cli::try_parse_from(["gh-live", "watch", "https://github.com/Acme/App/pull/3", "acme", "--kind", "pr", "--state", "s"]).unwrap();
        let Cmd::Watch { repos, run, json } = cli.cmd else { panic!("not watch") };
        assert_eq!(repos, ["acme/app", "acme/*"]);
        assert!(!json);
        assert_eq!(run.filter.kind, ["pr"]);
        assert!(Cli::try_parse_from(["gh-live", "watch"]).is_err(), "a repo is required");
        assert!(Cli::try_parse_from(["gh-live", "watch", "a/b", "--json", "--text"]).is_err());
        assert!(Cli::try_parse_from(["gh-live", "watch", "https://gitlab.com/a/b"]).is_err());
        let Cmd::Tail(run) = Cli::try_parse_from(["gh-live", "tail", "--repo", "git@github.com:A/B.git"]).unwrap().cmd else { panic!() };
        assert_eq!(run.filter.repo, ["a/b"]);
    }

    #[test]
    fn text_lines_carry_seq_repo_number_and_url() {
        let f = Filter { text: true, ..Default::default() };
        let line = f.render(42, &json!({"kind": "pr", "action": "opened", "repo": "acme/app", "number": 3, "title": "Fix", "author": "alice", "url": "https://github.com/acme/app/pull/3"}));
        assert_eq!(line, r#"[42] acme/app#3 pr opened "Fix" by alice https://github.com/acme/app/pull/3"#);
    }

    #[test]
    fn json_lines_put_seq_first() {
        let line = Filter::default().render(5, &json!({"kind": "push", "repo": "a/b"}));
        assert!(line.starts_with(r#"{"seq":5,"#), "{line}");
    }

    #[test]
    fn upgrade_is_a_subcommand_with_check_and_to() {
        let Cmd::Upgrade { check, to } = Cli::try_parse_from(["gh-live", "upgrade", "--check", "--to", "1.2.3"]).unwrap().cmd else { panic!("not upgrade") };
        assert!(check);
        assert_eq!(to.as_deref(), Some("1.2.3"));
        let Cmd::Upgrade { check, to } = Cli::try_parse_from(["gh-live", "upgrade"]).unwrap().cmd else { panic!("not upgrade") };
        assert!(!check && to.is_none());
        assert!(Cli::try_parse_from(["gh-live", "upgrade", "--force"]).is_err());
        // `start` is skipped for exactly what the JavaScript reads as upgrade.
        let words = |list: &[&str]| list.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        assert!(update_check::is_upgrade(&words(&["upgrade", "--check"])));
        assert!(!update_check::is_upgrade(&words(&["tail", "upgrade"])));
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

    #[test]
    fn the_hub_is_named_as_people_write_it() {
        let base = |url: &str| Hub { stream: stream_url(url), key: None }.base();
        assert_eq!(base("https://hooks.example.com/"), "https://hooks.example.com");
        assert_eq!(base("http://localhost:8787"), "http://localhost:8787");
        assert_eq!(base("wss://hooks.example.com/github/stream"), "https://hooks.example.com");
    }

    #[test]
    fn a_copy_not_from_npm_is_told_how_it_is_updated() {
        let home = Path::new("/home/u/.cargo");
        assert_eq!(origin(Path::new("/home/u/.cargo/bin/gh-live"), Some(home)), Origin::Cargo);
        assert_eq!(origin(Path::new("/opt/rust/bin/gh-live"), Some(Path::new("/opt/rust"))), Origin::Cargo, "CARGO_HOME");
        assert_eq!(origin(Path::new("/root/.cargo/bin/gh-live"), None), Origin::Cargo, "~/.cargo by its name");
        assert_eq!(origin(Path::new("/home/u/.local/share/gh/extensions/gh-live/gh-live"), Some(home)), Origin::GhExtension);
        #[cfg(windows)]
        {
            assert_eq!(origin(Path::new(r"C:\Users\u\AppData\Local\GitHub CLI\extensions\gh-live\gh-live.exe"), None), Origin::GhExtension);
            assert_eq!(origin(Path::new(r"C:\Users\u\.cargo\bin\gh-live.exe"), None), Origin::Cargo);
        }
        assert_eq!(origin(Path::new("/home/u/src/gh-live/cli/target/release/gh-live"), Some(home)), Origin::Other);
        assert_eq!(origin(Path::new("/usr/local/bin/gh-live"), Some(home)), Origin::Other);

        let exe = Path::new("/x/gh-live");
        assert_eq!(not_from_npm(Origin::Cargo, exe, None), "gh-live upgrade: this gh-live was installed with cargo, which updates it:\n  cargo install gh-live");
        assert_eq!(not_from_npm(Origin::Cargo, exe, Some("v0.5.0")), "gh-live upgrade: this gh-live was installed with cargo, which updates it:\n  cargo install gh-live --version 0.5.0");
        assert_eq!(not_from_npm(Origin::Cargo, exe, Some("next")), not_from_npm(Origin::Cargo, exe, None), "a dist-tag means nothing to cargo");
        assert_eq!(
            not_from_npm(Origin::GhExtension, exe, None),
            "gh-live upgrade: this gh-live is the GitHub CLI extension, which gh updates (add --dry-run to only check):\n  gh extension upgrade live"
        );
        assert!(not_from_npm(Origin::GhExtension, exe, Some("0.5.0")).ends_with("gh extension remove live && gh extension install snomiao/gh-live --pin v0.5.0"));
        assert!(not_from_npm(Origin::Other, exe, None).starts_with("gh-live upgrade: this gh-live (/x/gh-live) is not an npm, cargo or GitHub CLI install"));
    }

    #[test]
    fn install_text() {
        let f = Filter { text: true, ..Default::default() };
        let ev = json!({"kind": "install", "action": "created", "repo": "acme/*", "app": "gh-live-acme", "selection": "all", "count": 40, "sender": "bob"});
        assert_eq!(f.render(9, &ev), "[9] acme/* app gh-live-acme created (all repos) by bob");
        let ev = json!({"kind": "install", "action": "added", "repo": "acme/*", "app": "gh-live-acme", "selection": "selected", "count": 1, "sender": "bob"});
        assert_eq!(f.render(10, &ev), "[10] acme/* app gh-live-acme added (1 repo) by bob");
    }
}
