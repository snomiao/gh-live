//! gh-compatible fast commands: the dispatcher and everything it needs.
//!
//! Lane B. `try_dispatch` is the first line of `main()`: mode detection (shim / extension / direct), the
//! classification pipeline of spec 2.1, serve-or-exec, `GH_LIVE_TRACE`. It is a pure argv/env check (no config
//! read, runtime, network or cwd lookup) for every command that is not `pr`, `issue` or `run`.
//!
//! Decision order for a served-looking command (the first failure is `Exec(reason)`: real gh runs with the
//! original argv and nothing has been printed):
//!   kill switches and recursion guard, command table, TTY, `-w/-t/-q`, the strict flag table (`Command::parse`),
//!   `GH_HOST`, id shape and repo resolution, the graduation gate, then the fetch and render (any `Fallback`,
//!   non-2xx status, bad shape, empty text result, or panic is also an exec). Output is buffered and printed
//!   only after everything succeeded. The owner is never a gate for serving (spec corrections, point 1);
//!   `fast_owner` only picks stream vs poll for a watch.

#![allow(dead_code)] // skeleton: remove at final integration, once the commands in cmd/* use args, types and gate

pub mod args;
pub mod gate;
pub mod realgh;
pub mod registry;
pub mod repo;
pub mod shim;
pub mod types;

#[cfg(test)]
pub(crate) mod testutil;

use self::types::{Clock, Command, Config, Fallback, Feature, Kind, Mode, Parsed, Reason, Repo, Res, Transport, WakeMsg};
use std::ffi::{OsStr, OsString};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;

/// The command groups gh-live may serve. Everything else is gh's (shim mode) or clap's (direct mode).
const GROUPS: [&str; 3] = ["pr", "issue", "run"];

/// Decide whether this invocation is a gh-compatible command and serve it. `Some(code)` means exit with it;
/// `None` means continue to clap. Never returns when it execs gh.
pub fn try_dispatch(args: impl IntoIterator<Item = OsString>) -> Option<i32> {
    let argv: Vec<OsString> = args.into_iter().collect();
    let env = |k: &str| std::env::var(k).ok();
    let cwd = || std::env::current_dir().unwrap_or_default();
    let tty = || std::io::stdout().is_terminal();
    let clock = crate::render::time::clock_from_env();
    let deps = Deps {
        env: &env,
        cwd: &cwd,
        tty: &tty,
        lookup: registry::lookup,
        graduated: gate::GRADUATED,
        transport: &real_transport,
        stream: &real_stream,
        clock: &*clock,
    };
    let trace = env("GH_LIVE_TRACE").is_some_and(|v| !v.is_empty() && v != "0");
    // A bug in a lane must not turn into broken output: a panic before the first byte falls back to gh. The
    // default hook would print the message (which could echo user data), so replace it.
    std::panic::set_hook(Box::new(move |info| {
        if trace {
            let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
            eprintln!("gh-live: internal error at {at} (falling back to gh)");
        }
    }));
    let stdout = std::io::stdout();
    let stderr = std::io::stderr();
    let outcome = route(&argv, &deps, &mut stdout.lock(), &mut stderr.lock());
    let _ = std::panic::take_hook();
    if trace { eprintln!("gh-live: {}", redact(&outcome.describe(), &secrets(&env))); }
    match outcome {
        Outcome::Native => None,
        Outcome::Done { code, .. } => Some(code),
        Outcome::Exec(_) => realgh::exec_passthrough(argv.get(1..).unwrap_or_default()),
    }
}

/// Whether the owner has a GitHub App on the hub (`config.json` `apps[].owner`, case-insensitive). It decides
/// only whether a watch subscribes to the hub stream; one-shot commands are served for any readable repo.
pub fn fast_owner(owner: &str) -> bool {
    let owner = owner.to_ascii_lowercase();
    crate::hubstream::config_owners().contains(&owner)
}

// ---------------------------------------------------------------------------------------------------------------
// Routing

/// Why gh runs instead of us. Superset of `Reason` for the cases that are not a classification failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Why {
    /// Not one of the eight served commands (shim mode: `gh auth status`, `gh pr create`, ...).
    Unmatched,
    /// `GH_LIVE_ACTIVE` is set: we were started by gh (or by ourselves); never serve nested.
    Nested,
    Reason(Reason),
}

impl std::fmt::Display for Why {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Why::Unmatched => write!(f, "unmatched"),
            Why::Nested => write!(f, "nested"),
            Why::Reason(r) => write!(f, "{r}"),
        }
    }
}

impl From<Fallback> for Why {
    fn from(f: Fallback) -> Self { Why::Reason(f.0) }
}

/// What `route` decided. Produced by `route`, consumed by `try_dispatch` and the tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Not ours: continue with clap.
    Native,
    /// Exec real gh with the original argv; nothing was written.
    Exec(Why),
    /// Served; `what` is for the trace.
    Done { code: i32, what: String },
}

impl Outcome {
    fn describe(&self) -> String {
        match self {
            Outcome::Native => "route=native".to_string(),
            Outcome::Exec(why) => format!("route=exec reason={why}"),
            Outcome::Done { code, what } => format!("route=serve {what} code={code}"),
        }
    }
}

/// A watch's wake source: the mode, the channel, and anything that must live as long as the watch.
pub(crate) struct Watch {
    pub mode: Mode,
    pub wake: mpsc::Receiver<WakeMsg>,
    pub _keepalive: Box<dyn std::any::Any>,
}

/// Everything `route` touches outside argv, injected so tests can run the whole pipeline in process.
pub(crate) struct Deps<'a> {
    pub env: &'a dyn Fn(&str) -> Option<String>,
    pub cwd: &'a dyn Fn() -> PathBuf,
    pub tty: &'a dyn Fn() -> bool,
    pub lookup: fn(&str, &str) -> Option<&'static dyn Command>,
    pub graduated: &'a [Feature],
    /// Builds the transport; called only when a fetch is about to happen.
    pub transport: &'a dyn Fn() -> Box<dyn Transport>,
    /// Builds the wake source of a watch; called only for a watch.
    pub stream: &'a dyn Fn(&Repo) -> Watch,
    pub clock: &'a dyn Clock,
}

fn set(env: &dyn Fn(&str) -> Option<String>, name: &str) -> bool {
    env(name).is_some_and(|v| !v.is_empty())
}

/// `argv[0]` file stem is `gh` (case-insensitive, `.exe` ignored): we are the shim.
fn is_shim_name(argv0: &OsStr) -> bool {
    Path::new(argv0).file_stem().and_then(OsStr::to_str).is_some_and(|s| s.eq_ignore_ascii_case("gh"))
}

/// The whole decision, and the serving when it is ours. `argv` includes the program name. Writes to `out` and
/// `err` only when the command was served in full (or a watch started producing output).
pub(crate) fn route(argv: &[OsString], d: &Deps, out: &mut dyn Write, err: &mut dyn Write) -> Outcome {
    let Some(argv0) = argv.first() else { return Outcome::Native };
    let args = &argv[1..];
    let first = args.first().and_then(|a| a.to_str());
    let shim = is_shim_name(argv0);
    // Extension mode (`GH_EXTENSION=1`) is routed exactly like direct mode: a native gh-live name wins over a gh
    // command of the same name, and only pr/issue/run are ours.
    let Some(group) = first.filter(|g| GROUPS.contains(g)) else {
        return if shim { Outcome::Exec(Why::Unmatched) } else { Outcome::Native };
    };
    let Some(sub) = args.get(1).and_then(|a| a.to_str()).filter(|s| !s.starts_with('-')) else {
        return Outcome::Exec(Why::Unmatched);
    };
    let Some(cmd) = (d.lookup)(group, sub) else { return Outcome::Exec(Why::Unmatched) };
    if (d.env)("GH_LIVE_DISABLE").is_some_and(|v| matches!(v.as_str(), "1" | "true" | "yes"))
        || (d.env)("GH_LIVE_FAST").is_some_and(|v| v == "0")
    {
        return Outcome::Exec(Why::Reason(Reason::Disabled));
    }
    if set(d.env, "GH_LIVE_ACTIVE") { return Outcome::Exec(Why::Nested); }
    let mut rest = Vec::with_capacity(args.len().saturating_sub(2));
    for a in &args[2..] {
        match a.to_str() {
            Some(s) => rest.push(s.to_string()),
            None => return Outcome::Exec(Why::Reason(Reason::Flag("<non-utf8>".into()))),
        }
    }
    let mut counting = Counting { inner: out, written: false };
    let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| serve(cmd, group, sub, &rest, d, &mut counting, err)));
    match attempt {
        Ok(Ok((code, what))) => Outcome::Done { code, what },
        Ok(Err(Served::Fell(fallback))) => Outcome::Exec(fallback.into()),
        Ok(Err(Served::Broke)) => Outcome::Done { code: 1, what: "failed after output".into() },
        // A panic: gh can still take over only if we have not printed anything yet.
        Err(_) if counting.written => Outcome::Done { code: 1, what: "internal error after output".into() },
        Err(_) => Outcome::Exec(Why::Reason(Reason::Parse)),
    }
}

/// How a serve attempt ended without a result.
enum Served {
    /// Nothing was printed: exec gh.
    Fell(Fallback),
    /// Something was printed already and then it failed (the error is on stderr): exit 1.
    Broke,
}

impl From<Fallback> for Served {
    fn from(f: Fallback) -> Self { Served::Fell(f) }
}

fn flag(s: &str) -> Fallback { Fallback(Reason::Flag(s.to_string())) }

/// Steps TTY to the end of the pipeline for a command that is in the table.
fn serve(cmd: &'static dyn Command, group: &str, sub: &str, rest: &[String], d: &Deps, out: &mut Counting, err: &mut dyn Write)
    -> Result<(i32, String), Served>
{
    let experimental = (d.env)("GH_LIVE_EXPERIMENTAL");
    let allowed = |f: Feature| gate::allowed_with(f, d.graduated, experimental.as_deref());

    // 2. stdout must be a pipe or a file, and nobody forced terminal behavior.
    // GH_DEBUG makes gh trace its requests on stderr, which a served command does not do.
    if set(d.env, "GH_DEBUG") { return Err(Reason::Flag("GH_DEBUG".into()).into_fell()); }
    if (d.tty)() || set(d.env, "GH_FORCE_TTY") || (d.env)("CLICOLOR_FORCE").is_some_and(|v| !v.is_empty() && v != "0") {
        return Err(Reason::Tty.into_fell());
    }
    // 3. Output modes we never produce (labels only: the strict flag table would reject them anyway).
    for a in rest.iter().take_while(|a| a.as_str() != "--") {
        let a = a.as_str();
        if a == "-w" || a == "--web" { return Err(Reason::Web.into_fell()); }
        if a == "-t" || a == "--template" || a.starts_with("--template=") { return Err(Reason::Template.into_fell()); }
        if (a == "-q" || a == "--jq" || a.starts_with("--jq=")) && !allowed(Feature::JqSubset) { return Err(Reason::Jq.into_fell()); }
    }
    // 1. The strict per-command flag table.
    let mut parsed = cmd.parse(rest)?;
    // 4. Hosts other than github.com are gh's.
    if let Some(host) = (d.env)("GH_HOST").filter(|h| !h.is_empty()) {
        if !host.eq_ignore_ascii_case("github.com") { return Err(Reason::Host.into_fell()); }
    }
    // The id decides the repo when it is a URL; otherwise it must be a plain number (or, for pr, a branch: gated).
    let url_repo = check_id(group, sub, &mut parsed, &allowed)?;
    // 5. Repo.
    let repo = match url_repo {
        Some(r) => r,
        None => repo::resolve(&parsed.raw, d.env, &(d.cwd)())?,
    };
    // 7. The graduation gate (spec correction 1: no owner gate).
    let feature = cmd.feature(&parsed);
    let mut needed = vec![feature];
    if parsed.follow.is_some() {
        needed.push(if parsed.json.is_some() { Feature::FollowJson } else { Feature::FollowText });
    }
    if let Some(f) = needed.into_iter().find(|f| !allowed(*f)) { return Err(Reason::Gate(f).into_fell()); }

    let what = format!("cmd={group} {sub} feature={} repo={}", feature.name(), repo.full());
    if parsed.follow.is_some() || parsed.watch || feature == Feature::RunWatch {
        serve_watch(cmd, &parsed, &repo, d, out, err).map(|code| (code, what))
    } else {
        serve_one_shot(cmd, &parsed, &repo, d, out, err).map(|code| (code, what))
    }
}

trait IntoFell {
    fn into_fell(self) -> Served;
}

impl IntoFell for Reason {
    fn into_fell(self) -> Served { Served::Fell(Fallback(self)) }
}

/// A plain run, PR or issue number: ASCII digits only.
fn plain_number(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// Validate the positional id of the commands that take one, and for a URL return its repo (and rewrite the
/// positional to the bare number, which is what the commands expect).
fn check_id(group: &str, sub: &str, parsed: &mut Parsed, allowed: &dyn Fn(Feature) -> bool) -> Result<Option<Repo>, Served> {
    let needs_id = matches!((group, sub), ("pr", "view") | ("pr", "checks") | ("issue", "view") | ("run", "view") | ("run", "watch"));
    if !needs_id { return Ok(None); }
    let pr = group == "pr";
    let Some(id) = parsed.id().map(str::to_string) else {
        // No argument: gh resolves the current branch's PR (0.5.1, gate NoArgPr); issue/run need an id.
        return if pr && !allowed(Feature::NoArgPr) { Err(Reason::Gate(Feature::NoArgPr).into_fell()) }
               else if pr { Ok(None) } else { Err(flag("<id>").0.into_fell()) };
    };
    if plain_number(&id) { return Ok(None); }
    if id.contains("://") {
        // gh 2.102 takes only a run id: a run URL is appended to the API path (parity run: HTTP 404, exit 1).
        if group == "run" { return Err(flag("<id>").0.into_fell()); }
        let (repo, number) = from_url(group, &id)?;
        if let Some(explicit) = parsed.repo.as_deref() {
            // -R next to a URL: only when they agree.
            if !repo::from_spec(explicit).is_ok_and(|r| r.same_as(&repo.full())) { return Err(Reason::Repo.into_fell()); }
        }
        parsed.raw.positionals[0] = number;
        return Ok(Some(repo));
    }
    if pr {
        // A branch name (or `#12`): gh resolves it through git config and upstream rules.
        return if allowed(Feature::NoArgPr) { Ok(None) } else { Err(Reason::Gate(Feature::NoArgPr).into_fell()) };
    }
    Err(flag("<id>").0.into_fell())
}

/// `https://github.com/o/r/pull/N`, `/issues/N` (a trailing slash, query and fragment are fine).
fn from_url(group: &str, url: &str) -> Result<(Repo, String), Served> {
    let bad = || Served::Fell(flag("<id>"));
    let (scheme, rest) = url.split_once("://").ok_or_else(bad)?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") { return Err(bad()); }
    let (host, path) = rest.split_once('/').ok_or_else(bad)?;
    if !host.eq_ignore_ascii_case("github.com") && !host.eq_ignore_ascii_case("www.github.com") { return Err(Reason::Host.into_fell()); }
    let path = path.split(['?', '#']).next().unwrap_or("").trim_end_matches('/');
    let seg: Vec<&str> = path.split('/').collect();
    let (owner, name, number) = match (group, seg.as_slice()) {
        ("pr", [o, n, "pull", id]) | ("issue", [o, n, "issues", id]) => (*o, *n, *id),
        _ => return Err(bad()),
    };
    if !plain_number(number) { return Err(bad()); }
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !ok(owner) || !ok(name) { return Err(bad()); }
    Ok((Repo { owner: owner.to_string(), name: name.to_string() }, number.to_string()))
}

/// Live fetch, render, print at the end. Everything before the final write can fall back to gh.
fn serve_one_shot(cmd: &dyn Command, parsed: &Parsed, repo: &Repo, d: &Deps, out: &mut Counting, err: &mut dyn Write) -> Result<i32, Served> {
    let transport = (d.transport)();
    let snapshot = cmd.fetch(&*transport, d.clock, parsed, repo)?;
    // Empty rule: gh prints its own "no open pull requests" style message in text mode; we do not guess it.
    if parsed.json.is_none() && snapshot.items.is_empty() { return Err(Reason::Empty.into_fell()); }
    let output = cmd.render(&snapshot, parsed, d.clock)?;
    if parsed.json.is_none() && output.stdout.is_empty() { return Err(Reason::Empty.into_fell()); }
    // A reader that went away: gh dies of SIGPIPE (the shell sees 141); other write errors are gh's exit 1.
    let written = out.write_all(output.stdout.as_bytes()).and_then(|_| out.flush());
    let _ = err.write_all(output.stderr.as_bytes());
    let _ = err.flush();
    if let Err(e) = written {
        return Ok(if e.kind() == std::io::ErrorKind::BrokenPipe { 141 } else { 1 });
    }
    Ok(output.code)
}

/// A writer that remembers whether anything was written (after the first byte we can no longer fall back).
struct Counting<'a> {
    inner: &'a mut dyn Write,
    written: bool,
}

impl Write for Counting<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if !buf.is_empty() { self.written = true; }
        self.inner.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> { self.inner.flush() }
}

/// `--follow`, `run watch`, `pr checks --watch`: the snapshot+stream loop owns the output.
fn serve_watch(cmd: &'static dyn Command, parsed: &Parsed, repo: &Repo, d: &Deps, out: &mut Counting, _err: &mut dyn Write) -> Result<i32, Served> {
    let spec = cmd.wake(parsed, repo).ok_or_else(|| flag("watch"))?;
    let kind = if parsed.follow.is_some() { Kind::Follow } else { Kind::Watch };
    let poll_secs = parsed.interval_secs.map(|s| s.max(1)).unwrap_or(spec.safety_poll_secs);
    let transport = (d.transport)();
    let Watch { mode, wake, _keepalive } = (d.stream)(repo);
    let cfg = Config::new(cmd, parsed, repo, kind, mode, poll_secs);
    let result = crate::live::join::run(&*transport, wake, d.clock, out, cfg);
    match result {
        Ok(code) => Ok(code),
        Err(f) if !out.written => Err(Served::Fell(f)),
        Err(f) => {
            eprintln!("gh-live: {} (after output; cannot fall back to gh)", f.0);
            Err(Served::Broke)
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Real dependencies

/// The transport used for real: ureq with a lazily fetched token.
fn real_transport() -> Box<dyn Transport> {
    crate::gh::http::install_default();
    let cache: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let token_fn = move || -> Res<String> {
        cache
            .get_or_init(|| token(&|k| std::env::var(k).ok(), &gh_auth_token))
            .clone()
            .ok_or(Fallback(Reason::NoToken))
    };
    Box::new(crate::gh::http::UreqTransport::new(Box::new(token_fn)))
}

/// `GH_TOKEN`, then `GITHUB_TOKEN`, then whatever `gh auth token` says (lazily, only when asked).
fn token(env: &dyn Fn(&str) -> Option<String>, from_gh: &dyn Fn() -> Option<String>) -> Option<String> {
    ["GH_TOKEN", "GITHUB_TOKEN"].iter()
        .find_map(|k| env(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty()))
        .or_else(from_gh)
}

fn gh_auth_token() -> Option<String> {
    let gh = realgh::find_real_gh()?;
    let output = std::process::Command::new(gh)
        .args(["auth", "token", "--hostname", "github.com"])
        .env("GH_LIVE_ACTIVE", "1")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() { return None; }
    let t = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (!t.is_empty() && !t.contains(char::is_whitespace)).then_some(t)
}

/// The hub stream when the owner has an app on the hub and there is a key; otherwise polling with gh's intervals.
fn real_stream(repo: &Repo) -> Watch {
    if fast_owner(&repo.owner) {
        if let Ok(hub) = crate::hubstream::hub(None) {
            if hub.key.is_some() {
                let wake = crate::live::join::spawn_stream(hub, crate::hubstream::NOW);
                return Watch { mode: Mode::Stream, wake, _keepalive: Box::new(()) };
            }
        }
    }
    // PollOnly: keep the sender alive so the channel does not look like a hub that went away.
    let (tx, wake) = mpsc::channel(1);
    Watch { mode: Mode::PollOnly, wake, _keepalive: Box::new(tx) }
}

// ---------------------------------------------------------------------------------------------------------------
// Trace and redaction

/// Values that must never appear in the trace: tokens and the hub key from the environment.
fn secrets(env: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    ["GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN", "GH_LIVE_KEY", "GHWH_KEY"].iter()
        .filter_map(|k| env(k))
        .map(|v| v.trim().to_string())
        .filter(|v| v.len() >= 4)
        .collect()
}

/// Replace every occurrence of a secret with `<redacted>`.
fn redact(text: &str, secrets: &[String]) -> String {
    secrets.iter().fold(text.to_string(), |t, s| t.replace(s.as_str(), "<redacted>"))
}

#[cfg(test)]
mod tests;
