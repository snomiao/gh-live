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

mod cache;
mod cmd;
mod compat;
mod gh;
mod hubstream;
mod js_fallback;
mod live;
mod render;
// Update notices and `gh-live upgrade` (README "Updates"): the rustify updates template v5, copied unchanged.
// Unused here: `TEMPLATE`, which names the template version the file was copied from.
#[allow(dead_code)]
#[rustfmt::skip]
mod update_check;

use clap::{Args, Parser, Subcommand};
use hubstream::{config_path, follow, hub, session, write_state, Fail, Frame, Hub, Since, NOW, VERSION};
use serde_json::Value;
use std::ffi::OsString;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::time::Instant;

const KINDS: [&str; 8] = ["pr", "issue", "comment", "review", "check", "push", "ping", "install"];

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
        /// Only events after this: an event number, how long ago (30m, -30m, 2h, 1d) or a time (2026-12-12T09:30:00Z).
        #[arg(long, default_value = "0", allow_hyphen_values = true)]
        since: Since,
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
    /// Install, remove or check a `gh` symlink that serves fast `pr`/`issue`/`run` commands.
    Shim {
        #[command(subcommand)]
        action: ShimCmd,
    },
    /// Anything else (repo, auth, api, ...) runs the real gh with the same arguments.
    #[command(external_subcommand)]
    External(Vec<OsString>),
}

#[derive(Subcommand)]
enum ShimCmd {
    /// Create a `gh` symlink to this binary (default dir ~/.gh-live/bin) and print the PATH line to add.
    Install { dir: Option<PathBuf> },
    /// Remove the shim symlink.
    Uninstall { dir: Option<PathBuf> },
    /// Show where the shim is and whether PATH finds it first.
    Status { dir: Option<PathBuf> },
}

#[derive(Args, Clone)]
struct Run {
    #[command(flatten)]
    filter: Filter,
    /// Start after this: an event number (0 = everything the hub still keeps), how long ago (30m, -30m, 2h, 1d) or a
    /// time (2026-12-12T09:30:00Z). Default: from now, or from --state. Times need a hub that sends them.
    #[arg(long, allow_hyphen_values = true)]
    since: Option<Since>,
    /// Start with the newest N matching events the hub kept and say how many older ones were left out, then follow.
    /// A saved --state position wins over it; it cannot be combined with --since.
    #[arg(long, value_name = "N", conflicts_with = "since")]
    last: Option<usize>,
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

fn main() {
    // gh-compatible fast commands come first: before clap, config, the runtime, js_fallback and the update check,
    // so a served or passed-through command never starts one.
    if let Some(code) = compat::try_dispatch(std::env::args_os()) { std::process::exit(code) }
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime").block_on(async_main());
}

async fn async_main() {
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
    match &cli.cmd {
        Cmd::Shim { action } => return Ok(match action {
            ShimCmd::Install { dir } => compat::shim::install(dir.as_deref()),
            ShimCmd::Uninstall { dir } => compat::shim::uninstall(dir.as_deref()),
            ShimCmd::Status { dir } => compat::shim::status(dir.as_deref()),
        }),
        Cmd::External(args) => compat::realgh::exec_passthrough(args),
        _ => {}
    }
    let hub = hub(cli.url).map_err(Fail::Other)?;
    let save = |state: &Option<PathBuf>, seq: u64| {
        if let Some(p) = state { if let Err(e) = write_state(p, seq) { eprintln!("gh-live: state {}: {e}", p.display()); } }
    };
    match cli.cmd {
        Cmd::Setup { .. } | Cmd::Upgrade { .. } | Cmd::Shim { .. } | Cmd::External(_) => unreachable!(), // setup above, upgrade in async_main, the rest dispatched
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
            let (mut since, cutoff) = since.resolve(hubstream::now_ms());
            let mut warned_at = false;
            loop {
                let (mut done, mut reset) = (false, false);
                let ok = session(&hub, since, deadline, &mut |f| match f {
                    Frame::Event(seq, ev, at) => {
                        since = since.max(seq);
                        match (cutoff, at) {
                            (Some(c), Some(t)) if t < c => return true,
                            (Some(_), None) if !warned_at => { eprintln!("{}", hubstream::NO_TIMES); warned_at = true; }
                            _ => {}
                        }
                        if filter.matches(&ev) { rows.push((seq, ev)); }
                        true
                    }
                    Frame::Hello { last, more, .. } => { reset = since > last && rows.is_empty(); done = !more; false }
                })
                .await?;
                if !ok { return Err(Fail::Other("timed out".into())); }
                if reset { since = 0; continue; }
                if done { break; }
            }
            let skip = rows.len().saturating_sub(limit);
            if skip > 0 {
                let total = rows.len();
                hubstream::note(filter.text, &format!("gh-live: showing the newest {limit} of {total} matching events (--limit {total} shows all)"));
            }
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
    use serde_json::json;

    #[test]
    fn last_takes_a_count_and_not_a_since() {
        let run = |args: &[&str]| Cli::try_parse_from(["gh-live", "tail"].iter().chain(args)).map(|c| match c.cmd { Cmd::Tail(r) => r, _ => panic!("not tail") });
        assert_eq!(run(&["--last", "10"]).unwrap().last, Some(10));
        assert_eq!(run(&[]).unwrap().last, None);
        assert!(run(&["--last", "ten"]).is_err());
        assert!(run(&["--last", "10", "--since", "30m"]).is_err(), "a count and a start point are two ways to say where to begin");
        assert_eq!(run(&["--last", "5", "--state", "/tmp/x"]).unwrap().last, Some(5));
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
