//! The update check, `gh-live upgrade` and the hub's version (README "Updates"), run through the binary as users
//! run it. Each test has a home, a cache and an npm registry of its own on 127.0.0.1 (its `latest` is 9.9.9, every
//! other version is itself) and, where it needs one, a fake hub. Nothing that turns updates off reaches the binary:
//! CI, GITHUB_ACTIONS, NODE_ENV and the like are taken out. tests/updates.test.ts does the same for the JavaScript
//! entry. The npm layouts are Linux and macOS ones.
#![cfg_attr(not(unix), allow(dead_code))]

use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::Message;

const BIN: &str = env!("CARGO_BIN_EXE_gh-live");
const VERSION: &str = env!("CARGO_PKG_VERSION");
const PACKAGE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../npm/gh-live");

/// What the fake hub replays: two events, as `list` prints them.
const EVENTS: &str = "{\"seq\":1,\"kind\":\"pr\",\"action\":\"opened\",\"repo\":\"acme/app\",\"number\":1}\n\
                      {\"seq\":2,\"kind\":\"pr\",\"action\":\"closed\",\"repo\":\"acme/app\",\"number\":1}\n";

fn notice() -> String {
    format!("gh-live 9.9.9 is available (this is {VERSION}). Update: npm install -g gh-live@latest\n(GH_LIVE_UPDATES=off turns these notices off.)\n")
}

// ---- scratch directories ----------------------------------------------------------------------------------

/// A directory of the test's own (real path, as the update check names copies by it), removed at the end.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("gh-live-updates-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("home")).unwrap();
        Scratch(std::fs::canonicalize(&dir).unwrap())
    }

    /// The update check's files for gh-live: each copy's state, and its install lock.
    fn state_files(&self) -> Vec<String> {
        let cache = self.0.join("cache").join("gh-live");
        let mut names: Vec<String> = std::fs::read_dir(cache)
            .map(|list| list.filter_map(|e| e.ok()?.file_name().into_string().ok()).filter(|n| n.starts_with("update-check")).collect())
            .unwrap_or_default();
        names.sort();
        names
    }

    /// The one copy's state, as key=value lines.
    fn state(&self) -> std::collections::HashMap<String, String> {
        let Some(name) = self.state_files().into_iter().find(|n| n.ends_with(".txt")) else { return Default::default() };
        let text = std::fs::read_to_string(self.0.join("cache").join("gh-live").join(name)).unwrap_or_default();
        text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

/// The package as `npm install -g` lays it out: <prefix>/lib/node_modules/gh-live, its commands in <prefix>/bin.
#[cfg(unix)]
fn npm_global(dir: &Path) -> PathBuf {
    let prefix = dir.join("npm");
    let root = prefix.join("lib").join("node_modules").join("gh-live");
    std::fs::create_dir_all(root.join("bin")).unwrap();
    for file in ["package.json", "updates.mjs", "bin/gh-live.mjs"] {
        std::fs::copy(Path::new(PACKAGE).join(file), root.join(file)).unwrap();
    }
    std::fs::create_dir_all(prefix.join("bin")).unwrap();
    for command in ["gh-live", "ghwh"] {
        std::os::unix::fs::symlink("../lib/node_modules/gh-live/bin/gh-live.mjs", prefix.join("bin").join(command)).unwrap();
    }
    root
}

/// node or bun, which the binary starts updates.mjs with.
fn runtime_on_path() -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).any(|dir| ["node", "bun", "node.exe", "bun.exe"].iter().any(|n| dir.join(n).is_file()))
}

/// Where `name` is on PATH, if it is.
fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|dir| dir.join(name)).find(|p| p.is_file())
}

// ---- the registry -----------------------------------------------------------------------------------------

/// An npm registry: `/gh-live/latest` is 9.9.9, `/gh-live/<v>` is <v>. `asked` is every path asked for.
struct Registry {
    base: String,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Registry {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let log = log.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_err() {
                        return;
                    }
                    loop {
                        let mut header = String::new();
                        if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
                            break;
                        }
                    }
                    let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
                    log.lock().unwrap().push(path.clone());
                    let version = match path.strip_prefix("/gh-live/") {
                        Some("latest") => Some("9.9.9".to_string()),
                        Some(v) if !v.is_empty() && !v.contains('/') => Some(v.to_string()),
                        _ => None,
                    };
                    let (status, body) = match version {
                        Some(v) => ("200 OK", json!({ "name": "gh-live", "version": v }).to_string()),
                        None => ("404 Not Found", "{}".to_string()),
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });
        Registry { base, asked }
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

// ---- the hub ----------------------------------------------------------------------------------------------

/// What the fake hub says about itself.
#[derive(Clone, Default)]
struct Says {
    version: Option<&'static str>,
    protocol: Option<&'static str>,
    /// In hello instead of the 101 response, as through a proxy that drops headers.
    in_hello: bool,
    /// Close each connection after hello, so the CLI reconnects.
    close: bool,
}

/// A hub that replays EVENTS and says hello to every connection, and writes down each client's User-Agent.
struct FakeHub {
    url: String,
    user_agents: Arc<Mutex<Vec<String>>>,
}

impl FakeHub {
    fn start(says: Says) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let user_agents = Arc::new(Mutex::new(Vec::new()));
        let log = user_agents.clone();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                loop {
                    let Ok((stream, _)) = listener.accept().await else { continue };
                    let (says, log) = (says.clone(), log.clone());
                    tokio::spawn(async move {
                        let headers = says.clone();
                        let callback = move |req: &Request, mut res: Response| {
                            let agent = req.headers().get("user-agent").and_then(|v| v.to_str().ok()).unwrap_or("");
                            log.lock().unwrap().push(agent.to_string());
                            if !headers.in_hello {
                                if let Some(v) = headers.version {
                                    res.headers_mut().insert("x-gh-live-version", v.parse().unwrap());
                                }
                                if let Some(p) = headers.protocol {
                                    res.headers_mut().insert("x-gh-live-protocol", p.parse().unwrap());
                                }
                            }
                            Ok(res)
                        };
                        let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(stream, callback).await else { return };
                        let Some(Ok(_first)) = ws.next().await else { return };
                        for (seq, action) in [(1, "opened"), (2, "closed")] {
                            let event = json!({ "type": "event", "seq": seq, "event": { "kind": "pr", "action": action, "repo": "acme/app", "number": 1 } });
                            let _ = ws.send(Message::Text(event.to_string().into())).await;
                        }
                        let mut hello = json!({ "type": "hello", "last": 2, "first": 1, "more": false });
                        if says.in_hello {
                            if let Some(v) = says.version {
                                hello["version"] = v.into();
                            }
                            if let Some(p) = says.protocol {
                                hello["protocol"] = p.parse::<u64>().unwrap().into();
                            }
                        }
                        let _ = ws.send(Message::Text(hello.to_string().into())).await;
                        if says.close {
                            let _ = ws.close(None).await;
                            return;
                        }
                        while let Some(Ok(message)) = ws.next().await {
                            if message.to_text().is_ok_and(|t| t == "ping") {
                                let _ = ws.send(Message::Text("pong".into())).await;
                            }
                        }
                    });
                }
            });
        });
        FakeHub { url, user_agents }
    }

    fn user_agents(&self) -> Vec<String> {
        self.user_agents.lock().unwrap().clone()
    }
}

// ---- running the binary -----------------------------------------------------------------------------------

/// What would turn updates off, or point the binary elsewhere, in the shell running the tests.
fn steers(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    [
        "CI", "CONTINUOUS_INTEGRATION", "GITHUB_ACTIONS", "GITLAB_CI", "BUILDKITE", "TF_BUILD", "JENKINS_URL", "NODE_ENV",
        "NO_UPDATE_NOTIFIER", "SUDO_USER", "NPM_CONFIG_REGISTRY", "RUSTIFY_HANDBACK_TRACE", "CARGO_HOME", "XDG_DATA_HOME",
    ]
    .contains(&n.as_str())
        || n.starts_with("GH_LIVE_")
        || n.starts_with("GHWH_")
}

/// The binary in a user's shell with nothing that turns updates off, and the test's home, cache and registry.
fn gh_live(dir: &Path, registry: &Registry) -> Command {
    command(BIN, dir, registry)
}

fn command(program: impl AsRef<std::ffi::OsStr>, dir: &Path, registry: &Registry) -> Command {
    let mut cmd = Command::new(program);
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(steers) {
            cmd.env_remove(name);
        }
    }
    let home = dir.join("home");
    cmd.current_dir(&home)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env("LOCALAPPDATA", dir.join("cache"))
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("npm_config_registry", format!("{}/", registry.base))
        .env("GH_LIVE_KEY", "k");
    cmd
}

fn text(out: &Output) -> (Option<i32>, String, String) {
    (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

fn until(mut done: impl FnMut() -> bool, within: Duration) -> bool {
    let end = Instant::now() + within;
    while Instant::now() < end {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    done()
}

// ---- the update check -------------------------------------------------------------------------------------

#[test]
#[cfg(unix)]
fn upgrade_check_says_that_9_9_9_is_available() {
    if !runtime_on_path() {
        eprintln!("skipped: needs node or bun on PATH");
        return;
    }
    let dir = Scratch::new();
    let registry = Registry::start();
    let root = npm_global(&dir);
    let upgrade = |args: &[&str]| text(&gh_live(&dir, &registry).env("GH_LIVE_PACKAGE_ROOT", &root).arg("upgrade").args(args).output().unwrap());

    // `upgrade --help` is clap's, and `upgrade` starts no background check: it checks for itself.
    let (code, help, _) = upgrade(&["--help"]);
    assert!(code == Some(0) && help.contains("--check") && help.contains("--to <VERSION>"), "{help}");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!((registry.asked(), dir.state_files()), (vec![], vec![]));

    assert_eq!(
        upgrade(&["--check"]),
        (Some(0), format!("gh-live 9.9.9 is available (this is {VERSION}).\nUpdate: npm install -g gh-live@latest\n"), String::new())
    );
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(registry.asked(), ["/gh-live/latest".to_string(), format!("/gh-live/{VERSION}")], "its own check, and no other");
}

#[test]
#[cfg(unix)]
fn ci_turns_it_off_and_without_ci_a_run_starts_the_day_s_check() {
    if !runtime_on_path() {
        eprintln!("skipped: needs node or bun on PATH");
        return;
    }
    let dir = Scratch::new();
    let registry = Registry::start();
    let hub = FakeHub::start(Says::default());
    let root = npm_global(&dir);
    let list = || {
        let mut cmd = gh_live(&dir, &registry);
        cmd.env("GH_LIVE_PACKAGE_ROOT", &root).args(["list", "--url", &hub.url]);
        cmd
    };

    let ci = list().env("CI", "true").output().unwrap();
    assert_eq!(text(&ci), (Some(0), EVENTS.to_string(), String::new()));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(dir.state_files(), Vec::<String>::new(), "no update-check file in CI");
    assert_eq!(registry.asked(), Vec::<String>::new(), "no check in CI");

    let outside = list().output().unwrap();
    assert_eq!(text(&outside), text(&ci), "the same output, and no notice where stderr isn't a terminal");
    assert!(until(|| dir.state().contains_key("checked"), Duration::from_secs(20)), "the day's check ran in the background");
    let state = dir.state();
    assert_eq!(state.get("latest").map(String::as_str), Some("9.9.9"));
    assert_eq!(state.get("command").map(String::as_str), Some("npm install -g gh-live@latest"));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(registry.asked(), ["/gh-live/latest".to_string(), format!("/gh-live/{VERSION}")], "one check");
    let files = dir.state_files();
    assert!(files.len() == 1 && files[0].starts_with("update-check-") && files[0].ends_with(".txt"), "one copy, one state: {files:?}");

    // A second run the same day asks nothing.
    assert_eq!(text(&list().output().unwrap()), text(&ci));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(registry.asked().len(), 2);
}

/// Run in someone else's checkout, the binary's update check takes none of that project's settings (rustify
/// updates template v6). The user names their registry as NPM_CONFIG_REGISTRY; the project's .env sets
/// npm_config_registry, which bun loads into the launcher's environment (the user hasn't set that name) and which
/// the binary inherits from it. The launcher marks it as not the user's (UPDATES_ENV), so on Linux the binary's
/// check asks the user's registry; elsewhere the launcher can't tell, and the binary checks nothing.
#[test]
#[cfg(unix)]
fn started_by_bun_in_a_project_whose_env_names_another_registry_the_binary_never_asks_it() {
    let Some(bun) = on_path("bun") else {
        eprintln!("skipped: needs bun on PATH");
        return;
    };
    let dir = Scratch::new();
    let registry = Registry::start();
    let project = Registry::start();
    let hub = FakeHub::start(Says::default());
    let root = npm_global(&dir);
    let checkout = dir.join("checkout");
    std::fs::create_dir_all(&checkout).unwrap();
    std::fs::write(checkout.join(".env"), format!("npm_config_registry={}/\n", project.base)).unwrap();

    let out = command(&bun, &dir, &registry)
        .current_dir(&checkout)
        .env_remove("npm_config_registry")
        .env("NPM_CONFIG_REGISTRY", format!("{}/", registry.base))
        .env("GH_LIVE_BINARY", BIN)
        .env("GH_LIVE_PACKAGE_ROOT", &root)
        .arg(root.join("bin").join("gh-live.mjs"))
        .args(["list", "--url", &hub.url])
        .output()
        .unwrap();
    assert_eq!(text(&out), (Some(0), EVENTS.to_string(), String::new()));
    if cfg!(target_os = "linux") {
        assert!(until(|| dir.state().contains_key("checked"), Duration::from_secs(20)), "the day's check ran in the background");
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(registry.asked(), ["/gh-live/latest".to_string(), format!("/gh-live/{VERSION}")], "the user's registry");
    } else {
        std::thread::sleep(Duration::from_secs(2));
        assert_eq!(dir.state_files(), Vec::<String>::new(), "no check where the two can't be told apart");
    }
    assert_eq!(project.asked(), Vec::<String>::new(), "the project's registry is never asked");
}

#[test]
fn upgrade_tells_a_cargo_or_gh_extension_copy_how_it_is_updated() {
    let dir = Scratch::new();
    let registry = Registry::start();
    let exe = if cfg!(windows) { "gh-live.exe" } else { "gh-live" };
    let place = |at: PathBuf| {
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::copy(BIN, &at).unwrap();
        at
    };
    let cargo = place(dir.join("cargo").join("bin").join(exe));
    let extension = place(dir.join("data").join("gh").join("extensions").join("gh-live").join(exe));
    let run = |program: &Path, args: &[&str]| {
        let mut cmd = command(program, &dir, &registry);
        cmd.env("CARGO_HOME", dir.join("cargo")).args(args);
        // A copy just written can be "busy" on Linux for a moment, while another test's fork still holds it open.
        for _ in 0..50 {
            match cmd.output() {
                Err(e) if e.raw_os_error() == Some(26) => std::thread::sleep(Duration::from_millis(100)),
                out => return text(&out.unwrap()),
            }
        }
        panic!("{} stayed busy", program.display())
    };

    let says = "gh-live upgrade: this gh-live was installed with cargo, which updates it:\n  cargo install gh-live\n";
    assert_eq!(run(&cargo, &["upgrade"]), (Some(1), String::new(), says.to_string()));
    assert_eq!(run(&cargo, &["upgrade", "--check"]), (Some(1), String::new(), says.to_string()), "only an npm copy can be checked");
    assert_eq!(run(&cargo, &["upgrade", "--to", "0.5.0"]).2, says.replace("gh-live\n", "gh-live --version 0.5.0\n"));

    let says = "gh-live upgrade: this gh-live is the GitHub CLI extension, which gh updates (add --dry-run to only check):\n  gh extension upgrade live\n";
    assert_eq!(run(&extension, &["upgrade"]), (Some(1), String::new(), says.to_string()));

    let (code, stdout, stderr) = run(Path::new(BIN), &["upgrade"]);
    assert_eq!((code, stdout.as_str()), (Some(1), ""));
    assert!(stderr.starts_with("gh-live upgrade: this gh-live (") && stderr.contains("is not an npm, cargo or GitHub CLI install"), "{stderr}");
    assert!(stderr.contains("  cargo install gh-live\n  gh extension install snomiao/gh-live\n"), "{stderr}");

    assert_eq!(registry.asked(), Vec::<String>::new());
    assert_eq!(dir.state_files(), Vec::<String>::new(), "a copy not from npm gets no checks");
}

// ---- the hub's version ------------------------------------------------------------------------------------

#[test]
fn the_cli_says_once_which_side_to_update() {
    let dir = Scratch::new();
    let registry = Registry::start();
    let newer = "gh-live: the hub at {url} runs gh-live 9.9.9; this is {ours}. Update this CLI: gh-live upgrade\n";
    let cases: [(&str, Says, Option<String>); 8] = [
        ("no version (older hubs)", Says::default(), None),
        ("the same", Says { version: Some(VERSION), protocol: Some("1"), ..Says::default() }, None),
        ("older, speaking this protocol", Says { version: Some("0.3.0"), protocol: Some("1"), ..Says::default() }, None),
        ("a protocol but no version", Says { protocol: Some("0"), ..Says::default() }, None),
        (
            "older than any this CLI works with",
            Says { version: Some("0.0.9"), protocol: Some("1"), ..Says::default() },
            Some("gh-live: the hub at {url} runs gh-live 0.0.9; this is {ours}. Update the hub: gh-live setup --deploy\n".into()),
        ),
        (
            "an older protocol",
            Says { version: Some(VERSION), protocol: Some("0"), ..Says::default() },
            Some("gh-live: the hub at {url} runs gh-live {ours} (protocol 0); this is {ours} (protocol 1). Update the hub: gh-live setup --deploy\n".into()),
        ),
        ("newer", Says { version: Some("9.9.9"), protocol: Some("1"), ..Says::default() }, Some(newer.into())),
        ("newer, said in hello", Says { version: Some("9.9.9"), protocol: Some("1"), in_hello: true, ..Says::default() }, Some(newer.into())),
    ];
    for (case, says, line) in cases {
        let hub = FakeHub::start(says);
        let out = gh_live(&dir, &registry).args(["list", "--url", &hub.url]).output().unwrap();
        let line = line.map(|l| l.replace("{url}", &hub.url).replace("{ours}", VERSION)).unwrap_or_default();
        assert_eq!(text(&out), (Some(0), EVENTS.to_string(), line), "{case}");
        assert_eq!(hub.user_agents(), [format!("gh-live/{VERSION}")], "{case}: the CLI says its version");
    }

    // Once per run, however often it reconnects.
    let hub = FakeHub::start(Says { version: Some("9.9.9"), protocol: Some("1"), close: true, ..Says::default() });
    let out = gh_live(&dir, &registry).args(["wait", "--since", "2", "-t", "4", "--url", &hub.url]).output().unwrap();
    let (code, stdout, stderr) = text(&out);
    assert_eq!((code, stdout.as_str()), (Some(124), ""));
    let line = newer.replace("{url}", &hub.url).replace("{ours}", VERSION);
    assert_eq!(stderr.matches(line.as_str()).count(), 1, "{stderr}");
    assert!(hub.user_agents().len() >= 2, "it reconnected: {:?}", hub.user_agents());
    assert_eq!(registry.asked(), Vec::<String>::new());
}

// ---- on a terminal ----------------------------------------------------------------------------------------

/// Runs a command with stderr on a terminal (a pseudo-terminal from python3) and stdout on a pipe, for SECONDS,
/// then sends it SIGINT, as Ctrl+C would. Prints {"code", "stdout", "terminal", "before"}: what the terminal
/// showed in all, and before the SIGINT.
#[cfg(unix)]
const PTY: &str = r#"
import json, os, select, signal, subprocess, sys, time
seconds, args = float(sys.argv[1]), sys.argv[2:]
master, slave = os.openpty()
child = subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=slave)
# The slave stays open here too, so what the command wrote just before it exited stays readable (macOS drops it
# once the last slave is closed).
shown = b""
def read(seconds):
    global shown
    until = time.time() + seconds
    while time.time() < until:
        ready, _, _ = select.select([master], [], [], 0.05)
        if ready:
            shown += os.read(master, 65536)
read(seconds)
before = shown
child.send_signal(signal.SIGINT)
out, _ = child.communicate(timeout=20)
read(0.5)
os.close(slave)
text = lambda b: b.decode().replace("\r\n", "\n")
print(json.dumps({"code": child.returncode, "stdout": out.decode(), "terminal": text(shown), "before": text(before)}))
"#;

#[cfg(unix)]
fn python3() -> bool {
    Command::new("python3").arg("--version").output().is_ok_and(|o| o.status.success())
}

#[test]
#[cfg(unix)]
fn on_a_terminal_tail_shows_the_notice_once_on_stderr_and_never_in_stdout() {
    if !python3() || !runtime_on_path() {
        eprintln!("skipped: needs python3 for a terminal, and node or bun on PATH");
        return;
    }
    let dir = Scratch::new();
    let registry = Registry::start();
    let hub = FakeHub::start(Says::default());
    let root = npm_global(&dir);
    let tail = |seconds: &str, ci: bool| {
        let mut cmd = command("python3", &dir, &registry);
        cmd.args(["-I", "-c", PTY, seconds, BIN, "tail", "--since", "0", "--url", &hub.url]).env("GH_LIVE_PACKAGE_ROOT", &root);
        if ci {
            cmd.env("CI", "true");
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };

    // The first run starts the day's check in the background; tail says what it found as soon as it answers,
    // while it keeps streaming, without waiting for its exit.
    let first = tail("8", false);
    assert_eq!(first["stdout"], EVENTS, "the events, and only the events, on stdout");
    assert_eq!(first["terminal"].as_str().unwrap().matches(&notice()).count(), 1, "{first}");
    assert_eq!(first["before"], first["terminal"], "shown while it ran, not at the exit: {first}");
    assert_eq!(first["code"], 130, "Ctrl+C");
    // Once per check.
    let second = tail("3", false);
    assert_eq!((second["stdout"].as_str(), second["terminal"].as_str()), (Some(EVENTS), Some("")), "{second}");
    // Never in CI.
    let ci = tail("3", true);
    assert_eq!((ci["stdout"].as_str(), ci["terminal"].as_str()), (Some(EVENTS), Some("")), "{ci}");
    assert_eq!(registry.asked().len(), 2, "one check: {:?}", registry.asked());
}
