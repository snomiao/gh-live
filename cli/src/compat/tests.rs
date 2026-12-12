//! End-to-end tests of the dispatcher with a test-only `Command` registered through an injected lookup: they run the
//! whole `route` pipeline in process (argv in, serve-or-exec decision and the bytes written out) without the
//! network, the real environment or a real gh. The binary-level passthrough tests (fake gh) are in
//! `cli/tests/passthrough.rs`.

use super::args::{self, FlagSpec};
use super::testutil::TempDir;
use super::types::*;
use super::*;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Mutex;

// --- the test-only command ------------------------------------------------------------------------------------

struct TestCmd {
    text: Feature,
    json: Feature,
    watchable: bool,
}

const SPEC: &[FlagSpec] = &[
    args::REPO, args::JSON, args::LIMIT,
    FlagSpec { long: "state", short: Some('s'), takes_value: true, repeatable: false },
    FlagSpec { long: "follow", short: None, takes_value: false, repeatable: false },
    FlagSpec { long: "watch", short: None, takes_value: false, repeatable: false },
];

impl Command for TestCmd {
    fn feature(&self, p: &Parsed) -> Feature { if p.json.is_some() { self.json } else { self.text } }

    fn parse(&self, argv: &[String]) -> Res<Parsed> { Parsed::from_raw(args::parse(SPEC, argv)?) }

    fn fetch(&self, t: &dyn Transport, c: &dyn Clock, p: &Parsed, repo: &Repo) -> Res<Snapshot> {
        if p.raw.value("state") == Some("panic") { panic!("boom"); }
        let v = t.graphql("query", &json!({ "repo": repo.full(), "id": p.id(), "limit": p.limit }))?;
        let items = v.get("items").and_then(Value::as_array).ok_or(Fallback(Reason::Parse))?;
        let items = items.iter().map(|i| (Key(i["number"].to_string()), i.clone())).collect();
        Ok(Snapshot { items, fetched_ms: c.now_ms() })
    }

    fn render(&self, s: &Snapshot, p: &Parsed, _c: &dyn Clock) -> Res<Out> {
        let code = if p.raw.value("state") == Some("exit8") { 8 } else { 0 };
        let stdout = if p.json.is_some() {
            format!("{}\n", Value::Array(s.items.iter().map(|(_, v)| v.clone()).collect()))
        } else {
            s.items.iter().map(|(_, v)| format!("{}\t{}\n", v["number"], v["title"].as_str().unwrap_or(""))).collect()
        };
        Ok(Out { stdout, stderr: String::new(), code })
    }

    fn wake(&self, _p: &Parsed, _repo: &Repo) -> Option<WakeSpec> {
        self.watchable.then_some(WakeSpec { kinds: &["pr"], predicate: |_, _| true, safety_poll_secs: 60 })
    }

    fn diff(&self, _prev: &Snapshot, _next: &Snapshot, _p: &Parsed) -> Vec<Change> { Vec::new() }

    fn is_pending(&self, _s: &Snapshot) -> bool { false }
}

static PR_LIST: TestCmd = TestCmd { text: Feature::PrListText, json: Feature::PrListJson, watchable: true };
static PR_VIEW: TestCmd = TestCmd { text: Feature::PrViewText, json: Feature::PrViewJson, watchable: false };
static PR_CHECKS: TestCmd = TestCmd { text: Feature::PrChecksText, json: Feature::PrChecksJson, watchable: false };
static ISSUE_VIEW: TestCmd = TestCmd { text: Feature::IssueViewText, json: Feature::IssueViewJson, watchable: false };
static RUN_VIEW: TestCmd = TestCmd { text: Feature::RunViewText, json: Feature::RunViewJson, watchable: false };
static RUN_WATCH: TestCmd = TestCmd { text: Feature::RunWatch, json: Feature::RunWatch, watchable: true };

fn lookup(group: &str, sub: &str) -> Option<&'static dyn Command> {
    let c: &'static dyn Command = match (group, sub) {
        ("pr", "list") => &PR_LIST,
        ("pr", "view") => &PR_VIEW,
        ("pr", "checks") => &PR_CHECKS,
        ("issue", "view") => &ISSUE_VIEW,
        ("run", "view") => &RUN_VIEW,
        ("run", "watch") => &RUN_WATCH,
        _ => return None,
    };
    Some(c)
}

// --- the fake world ---------------------------------------------------------------------------------------------

type Reply = Box<dyn Fn() -> Res<Value> + Send + Sync>;

struct FakeTransport {
    calls: std::sync::Arc<Mutex<Vec<Value>>>,
    reply: std::sync::Arc<Reply>,
}

impl Transport for FakeTransport {
    fn graphql(&self, _query: &str, vars: &Value) -> Res<Value> {
        self.calls.lock().unwrap().push(vars.clone());
        (self.reply)()
    }

    fn rest(&self, _path: &str, _etag: Option<&str>) -> Res<RestResp> { Err(Fallback(Reason::Todo("fake rest"))) }

    fn rest_paged(&self, _path: &str, _max_items: usize) -> Res<Vec<Value>> { Err(Fallback(Reason::Todo("fake rest_paged"))) }
}

fn two_items() -> Reply {
    Box::new(|| Ok(json!({ "items": [{"number": 1, "title": "one"}, {"number": 2, "title": "two"}] })))
}

struct Case {
    argv: Vec<OsString>,
    env: HashMap<String, String>,
    tty: bool,
    reply: Reply,
    graduated: Vec<Feature>,
    /// A directory holding a repo whose origin is github.com/cfg/repo, unless None.
    repo_dir: Option<TempDir>,
    /// Make every write to stdout fail with this error.
    fail_out: Option<std::io::ErrorKind>,
}

/// A stdout that has gone away.
struct FailWriter(std::io::ErrorKind);

impl Write for FailWriter {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> { Err(self.0.into()) }

    fn flush(&mut self) -> std::io::Result<()> { Err(self.0.into()) }
}

impl Case {
    fn new(argv: &[&str]) -> Case {
        let repo_dir = TempDir::new("case");
        std::fs::create_dir_all(repo_dir.path().join(".git")).unwrap();
        std::fs::write(repo_dir.path().join(".git/config"), "[remote \"origin\"]\n\turl = git@github.com:cfg/repo.git\n").unwrap();
        Case {
            argv: argv.iter().map(OsString::from).collect(),
            env: HashMap::new(),
            tty: false,
            reply: two_items(),
            graduated: Vec::new(),
            repo_dir: Some(repo_dir),
            fail_out: None,
        }
    }

    fn exp(mut self) -> Case { self.env.insert("GH_LIVE_EXPERIMENTAL".into(), "1".into()); self }

    fn env(mut self, k: &str, v: &str) -> Case { self.env.insert(k.into(), v.into()); self }

    fn tty(mut self) -> Case { self.tty = true; self }

    fn reply(mut self, r: Reply) -> Case { self.reply = r; self }

    fn graduated(mut self, f: &[Feature]) -> Case { self.graduated = f.to_vec(); self }

    fn fail_out(mut self, kind: std::io::ErrorKind) -> Case { self.fail_out = Some(kind); self }

    fn no_repo_dir(mut self) -> Case { self.repo_dir = None; self }

    fn run(self) -> Run {
        let env = self.env.clone();
        let env_fn = move |k: &str| env.get(k).cloned();
        let cwd_asked = Cell::new(0);
        let empty = TempDir::new("empty");
        let cwd_path = self.repo_dir.as_ref().map(|d| d.path().to_path_buf()).unwrap_or_else(|| empty.path().to_path_buf());
        let cwd_fn = || { cwd_asked.set(cwd_asked.get() + 1); cwd_path.clone() };
        let tty = self.tty;
        let tty_fn = move || tty;
        let calls = std::sync::Arc::new(Mutex::new(Vec::new()));
        let reply = std::sync::Arc::new(self.reply);
        let built = Cell::new(0);
        let transport_fn = || -> Box<dyn Transport> {
            built.set(built.get() + 1);
            Box::new(FakeTransport { calls: calls.clone(), reply: reply.clone() })
        };
        let streams = Cell::new(0);
        let stream_fn = |_: &Repo| {
            streams.set(streams.get() + 1);
            let (tx, rx) = mpsc::channel(1);
            Watch { mode: Mode::PollOnly, wake: rx, _keepalive: Box::new(tx) }
        };
        let clock = crate::render::time::FixedClock(1_700_000_000_000);
        let deps = Deps {
            env: &env_fn,
            cwd: &cwd_fn,
            tty: &tty_fn,
            lookup,
            graduated: &self.graduated,
            transport: &transport_fn,
            stream: &stream_fn,
            clock: &clock,
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let outcome = match self.fail_out {
            Some(kind) => route(&self.argv, &deps, &mut FailWriter(kind), &mut err),
            None => route(&self.argv, &deps, &mut out, &mut err),
        };
        let run = Run {
            outcome,
            out: String::from_utf8(out).unwrap(),
            err: String::from_utf8(err).unwrap(),
            calls: calls.lock().unwrap().clone(),
            cwd_asked: cwd_asked.get(),
            transports: built.get(),
            streams: streams.get(),
        };
        drop(empty);
        run
    }
}

struct Run {
    outcome: Outcome,
    out: String,
    err: String,
    calls: Vec<Value>,
    cwd_asked: usize,
    transports: usize,
    streams: usize,
}

impl Run {
    fn exec(&self) -> &Why {
        match &self.outcome {
            Outcome::Exec(why) => why,
            other => panic!("expected an exec, got {other:?}"),
        }
    }

    /// An exec decision must leave stdout and stderr untouched.
    fn assert_clean_exec(&self, why: Why) {
        assert_eq!(self.exec(), &why);
        assert_eq!((self.out.as_str(), self.err.as_str()), ("", ""), "nothing may be printed before an exec");
    }

    fn assert_served(&self, stdout: &str) {
        assert_eq!(self.outcome.describe().split_whitespace().next(), Some("route=serve"), "{:?}", self.outcome);
        assert_eq!(self.out, stdout);
        assert_eq!(self.err, "");
    }
}

fn reason(r: Reason) -> Why { Why::Reason(r) }

fn flag_why(f: &str) -> Why { Why::Reason(Reason::Flag(f.to_string())) }

const ROWS: &str = "1\tone\n2\ttwo\n";

// --- serve -----------------------------------------------------------------------------------------------------

#[test]
fn serves_in_direct_mode_for_any_repo_the_directory_names() {
    let run = Case::new(&["gh-live", "pr", "list"]).exp().run();
    run.assert_served(ROWS);
    assert_eq!(run.outcome, Outcome::Done { code: 0, what: "cmd=pr list feature=PrListText repo=cfg/repo".into() });
    assert_eq!(run.calls, vec![json!({"repo": "cfg/repo", "id": null, "limit": null})]);
}

#[test]
fn serves_in_shim_and_extension_modes() {
    for argv0 in ["gh", "/home/me/.gh-live/bin/gh", "C:\\x\\gh.exe", "GH", "/x/Gh.EXE"] {
        Case::new(&[argv0, "pr", "list"]).exp().run().assert_served(ROWS);
    }
    Case::new(&["gh-live", "pr", "list"]).exp().env("GH_EXTENSION", "1").run().assert_served(ROWS);
}

#[test]
fn flags_in_every_spelling_reach_the_command() {
    for args in [vec!["-L30"], vec!["-L", "30"], vec!["--limit=30"], vec!["--limit", "30"]] {
        let mut argv = vec!["gh-live", "pr", "list"];
        argv.extend(args);
        let run = Case::new(&argv).exp().run();
        run.assert_served(ROWS);
        assert_eq!(run.calls[0]["limit"], json!(30));
    }
}

#[test]
fn dash_r_names_the_repo_without_reading_the_directory() {
    let run = Case::new(&["gh-live", "pr", "list", "-R", "a/b"]).exp().no_repo_dir().run();
    run.assert_served(ROWS);
    assert_eq!(run.calls[0]["repo"], json!("a/b"));
    let run = Case::new(&["gh-live", "pr", "-R", "a/b", "list"]).exp().run();
    assert_eq!(run.exec(), &Why::Unmatched, "a flag between the group and the subcommand is gh's");
    let run = Case::new(&["gh-live", "pr", "list", "--repo=Own/Name"]).exp().run();
    assert_eq!(run.calls[0]["repo"], json!("Own/Name"));
}

#[test]
fn gh_repo_env_names_the_repo() {
    let run = Case::new(&["gh-live", "pr", "list"]).exp().env("GH_REPO", "env/repo").no_repo_dir().run();
    run.assert_served(ROWS);
    assert_eq!(run.calls[0]["repo"], json!("env/repo"));
}

#[test]
fn json_output_and_exit_codes_come_from_the_command() {
    let run = Case::new(&["gh-live", "pr", "list", "--json", "number,title"]).exp().run();
    run.assert_served("[{\"number\":1,\"title\":\"one\"},{\"number\":2,\"title\":\"two\"}]\n");
    let run = Case::new(&["gh-live", "pr", "list", "-s", "exit8"]).exp().run();
    assert_eq!(run.outcome, Outcome::Done { code: 8, what: "cmd=pr list feature=PrListText repo=cfg/repo".into() });
    assert_eq!(run.out, ROWS);
}

#[test]
fn an_empty_json_list_is_served_as_gh_does() {
    let run = Case::new(&["gh-live", "pr", "list", "--json", "number"]).exp()
        .reply(Box::new(|| Ok(json!({ "items": [] })))).run();
    run.assert_served("[]\n");
}

#[test]
fn the_command_runs_once_and_output_is_printed_at_the_end() {
    let run = Case::new(&["gh-live", "pr", "list"]).exp().run();
    assert_eq!((run.calls.len(), run.transports), (1, 1));
}

// --- exec: before the pipeline ------------------------------------------------------------------------------

#[test]
fn commands_that_are_not_ours_do_nothing_at_all() {
    let env_calls = RefCell::new(Vec::new());
    let env = |k: &str| { env_calls.borrow_mut().push(k.to_string()); None };
    let clock = crate::render::time::FixedClock(0);
    let deps = Deps {
        env: &env,
        cwd: &|| -> PathBuf { panic!("cwd must not be read for a non-matching command") },
        tty: &|| -> bool { panic!("tty must not be probed for a non-matching command") },
        lookup,
        graduated: &[],
        transport: &|| -> Box<dyn Transport> { panic!("no transport for a non-matching command") },
        stream: &|_: &Repo| -> Watch { panic!("no stream for a non-matching command") },
        clock: &clock,
    };
    let go = |argv: &[&str]| {
        let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
        route(&argv, &deps, &mut Vec::new(), &mut Vec::new())
    };
    // Direct and extension mode: clap's. The environment is not even read.
    for argv in [
        vec!["gh-live"], vec!["gh-live", "tail"], vec!["gh-live", "watch", "a/b"], vec!["gh-live", "wait"], vec!["gh-live", "list"],
        vec!["gh-live", "status"], vec!["gh-live", "setup"], vec!["gh-live", "shim", "install"], vec!["gh-live", "help"],
        vec!["gh-live", "--help"], vec!["gh-live", "-h"], vec!["gh-live", "--version"], vec!["gh-live", "-V"],
        vec!["gh-live", "--url", "https://h", "tail"], vec!["gh-live", "--state", "f"], vec!["gh-live", "--key", "k"],
        vec!["gh-live", "repo", "view"], vec!["gh-live", "auth", "status"], vec!["gh-live", "tial"], vec!["gh-live", "-R", "a/b", "pr", "list"],
    ] {
        assert_eq!(go(&argv), Outcome::Native, "{argv:?}");
    }
    // Shim mode: every other gh command is gh's, straight away.
    for argv in [
        vec!["gh"], vec!["gh", "auth", "status"], vec!["gh", "auth", "git-credential", "get"], vec!["gh", "repo", "view"],
        vec!["gh", "--version"], vec!["gh", "status"], vec!["gh", "api", "/user"], vec!["gh", "pr"], vec!["gh", "pr", "create"],
        vec!["gh", "pr", "-R", "a/b", "list"], vec!["gh", "issue", "create"], vec!["gh", "run", "rerun", "1"], vec!["gh", "issue", "checks"],
    ] {
        assert_eq!(go(&argv), Outcome::Exec(Why::Unmatched), "{argv:?}");
    }
    assert!(env_calls.borrow().is_empty(), "no environment lookups for non-matching commands: {:?}", env_calls.borrow());
}

#[test]
fn kill_switches_exec_immediately() {
    for (k, v) in [("GH_LIVE_DISABLE", "1"), ("GH_LIVE_DISABLE", "true"), ("GH_LIVE_FAST", "0")] {
        let run = Case::new(&["gh-live", "pr", "list"]).exp().env(k, v).run();
        run.assert_clean_exec(reason(Reason::Disabled));
        assert_eq!((run.transports, run.cwd_asked), (0, 0));
    }
    Case::new(&["gh-live", "pr", "list"]).exp().env("GH_LIVE_DISABLE", "0").env("GH_LIVE_FAST", "1").run().assert_served(ROWS);
    // Native commands are not affected by the switch.
    let run = Case::new(&["gh-live", "tail"]).env("GH_LIVE_DISABLE", "1").run();
    assert_eq!(run.outcome, Outcome::Native);
}

#[test]
fn the_recursion_guard_never_serves_nested() {
    let run = Case::new(&["gh", "pr", "list"]).exp().env("GH_LIVE_ACTIVE", "1").run();
    run.assert_clean_exec(Why::Nested);
    assert_eq!((run.transports, run.cwd_asked), (0, 0));
}

#[test]
fn a_terminal_is_gh_s() {
    Case::new(&["gh-live", "pr", "list"]).exp().tty().run().assert_clean_exec(reason(Reason::Tty));
    Case::new(&["gh-live", "pr", "list"]).exp().env("GH_FORCE_TTY", "1").run().assert_clean_exec(reason(Reason::Tty));
    Case::new(&["gh-live", "pr", "list"]).exp().env("GH_FORCE_TTY", "120").run().assert_clean_exec(reason(Reason::Tty));
    Case::new(&["gh-live", "pr", "list"]).exp().env("CLICOLOR_FORCE", "1").run().assert_clean_exec(reason(Reason::Tty));
    Case::new(&["gh-live", "pr", "list"]).exp().env("CLICOLOR_FORCE", "0").run().assert_served(ROWS);
    let run = Case::new(&["gh-live", "pr", "list"]).exp().tty().run();
    assert_eq!((run.transports, run.calls.len()), (0, 0), "no fetch when stdout is a terminal");
}

#[test]
fn a_failed_write_is_not_exit_zero() {
    use std::io::ErrorKind;
    // gh dies of SIGPIPE when the reader goes away (the shell sees 141); any other write error is exit 1.
    let run = Case::new(&["gh-live", "pr", "list"]).exp().fail_out(ErrorKind::BrokenPipe).run();
    assert!(matches!(run.outcome, Outcome::Done { code: 141, .. }), "{:?}", run.outcome);
    let run = Case::new(&["gh-live", "pr", "list"]).exp().fail_out(ErrorKind::StorageFull).run();
    assert!(matches!(run.outcome, Outcome::Done { code: 1, .. }), "{:?}", run.outcome);
}

#[test]
fn gh_debug_is_gh_s() {
    Case::new(&["gh-live", "pr", "list"]).exp().env("GH_DEBUG", "api").run().assert_clean_exec(reason(Reason::Flag("GH_DEBUG".into())));
    Case::new(&["gh-live", "pr", "list"]).exp().env("GH_DEBUG", "1").run().assert_clean_exec(reason(Reason::Flag("GH_DEBUG".into())));
    Case::new(&["gh-live", "pr", "list"]).exp().env("GH_DEBUG", "").run().assert_served(ROWS);
}

#[test]
fn json_fields_are_gh_s_to_judge_unless_they_are_exact() {
    let flag = |f: &str| reason(Reason::Flag(f.into()));
    // gh unions a repeated --json; we do not serve only the last one.
    Case::new(&["gh-live", "pr", "list", "--json", "number", "--json", "title"]).exp().run().assert_clean_exec(flag("json"));
    Case::new(&["gh-live", "pr", "list", "--json=number", "--json", "title"]).exp().run().assert_clean_exec(flag("json"));
    // Numbers are signed 64-bit in gh: i64::MAX + 1 is out of range there.
    Case::new(&["gh-live", "pr", "list", "-L", "9223372036854775808"]).exp().run().assert_clean_exec(flag("limit"));
    Case::new(&["gh-live", "pr", "list", "-L", "18446744073709551615"]).exp().run().assert_clean_exec(flag("limit"));
    Case::new(&["gh-live", "pr", "list", "-L", "9223372036854775807"]).exp().run().assert_served(ROWS);
}

#[test]
fn a_repo_spec_gh_would_reject_is_gh_s() {
    for spec in ["snomiao/agent-yes.git", " snomiao/agent-yes", "snomiao/agent-yes ", "HTTPS://github.com/snomiao/agent-yes"] {
        Case::new(&["gh-live", "pr", "list", "-R", spec]).exp().run().assert_clean_exec(reason(Reason::Repo));
        Case::new(&["gh-live", "pr", "list"]).exp().env("GH_REPO", spec).run().assert_clean_exec(reason(Reason::Repo));
    }
    Case::new(&["gh-live", "pr", "list", "-R", "snomiao/agent-yes"]).exp().run().assert_served(ROWS);
}

#[test]
fn web_template_and_jq_are_gh_s() {
    for (arg, why) in [
        (vec!["-w"], Reason::Web), (vec!["--web"], Reason::Web),
        (vec!["-t", "{{.x}}"], Reason::Template), (vec!["--template", "x"], Reason::Template), (vec!["--template={{.x}}"], Reason::Template),
        (vec!["-q", ".[0]"], Reason::Jq), (vec!["--jq", ".x"], Reason::Jq), (vec!["--jq=.x", "--json", "number"], Reason::Jq),
    ] {
        let mut argv = vec!["gh-live", "pr", "list"];
        argv.extend(arg.clone());
        let run = Case::new(&argv).graduated(&[Feature::PrListText, Feature::PrListJson]).run();
        run.assert_clean_exec(reason(why));
        assert_eq!(run.transports, 0, "{arg:?}");
    }
    // After `--` they are positionals, not flags.
    Case::new(&["gh-live", "pr", "list", "--", "-w"]).exp().run().assert_served(ROWS);
}

#[test]
fn jq_stays_gh_s_even_when_the_gate_is_open_until_a_command_accepts_it() {
    // With JqSubset allowed the dispatcher no longer labels -q, but the strict flag table still rejects it.
    let run = Case::new(&["gh-live", "pr", "list", "-q", ".x"]).exp().run();
    run.assert_clean_exec(flag_why("-q"));
}

#[test]
fn unknown_flags_are_gh_s() {
    for f in ["-S", "-A", "-l", "--bogus", "-Z", "-h", "--help", "--app"] {
        let run = Case::new(&["gh-live", "pr", "list", f]).exp().run();
        run.assert_clean_exec(flag_why(f));
        assert_eq!(run.transports, 0);
    }
    // Only the flag name is kept in the reason, never its value.
    let run = Case::new(&["gh-live", "pr", "list", "--bogus=sekret"]).exp().run();
    run.assert_clean_exec(flag_why("--bogus"));
    // A bad number is gh's to complain about.
    Case::new(&["gh-live", "pr", "list", "-L", "x"]).exp().run().assert_clean_exec(flag_why("limit"));
    Case::new(&["gh-live", "pr", "list", "--json", "a,,b"]).exp().run().assert_clean_exec(flag_why("json"));
}

#[test]
fn other_hosts_are_gh_s() {
    Case::new(&["gh-live", "pr", "list"]).exp().env("GH_HOST", "ghe.example.com").run().assert_clean_exec(reason(Reason::Host));
    Case::new(&["gh-live", "pr", "list", "-R", "ghe.example.com/a/b"]).exp().run().assert_clean_exec(reason(Reason::Host));
    Case::new(&["gh-live", "pr", "list"]).exp().env("GH_HOST", "github.com").run().assert_served(ROWS);
    Case::new(&["gh-live", "pr", "list"]).exp().env("GH_HOST", "").run().assert_served(ROWS);
}

#[test]
fn an_unresolvable_repo_is_gh_s() {
    let run = Case::new(&["gh-live", "pr", "list"]).exp().no_repo_dir().run();
    run.assert_clean_exec(reason(Reason::Repo));
    assert_eq!(run.transports, 0);
    Case::new(&["gh-live", "pr", "list", "-R", "nonsense"]).exp().run().assert_clean_exec(reason(Reason::Repo));
}

#[test]
fn the_gate_decides_the_format_and_is_not_the_owner() {
    // Nothing graduated, no experimental switch: gh.
    let run = Case::new(&["gh-live", "pr", "list"]).run();
    run.assert_clean_exec(reason(Reason::Gate(Feature::PrListText)));
    assert_eq!(run.transports, 0, "no fetch for a gated feature");
    Case::new(&["gh-live", "pr", "list", "--json", "number"]).run().assert_clean_exec(reason(Reason::Gate(Feature::PrListJson)));
    Case::new(&["gh-live", "pr", "list"]).env("GH_LIVE_EXPERIMENTAL", "0").run().assert_clean_exec(reason(Reason::Gate(Feature::PrListText)));
    // A graduated feature is served by default, a sibling format is not.
    Case::new(&["gh-live", "pr", "list"]).graduated(&[Feature::PrListText]).run().assert_served(ROWS);
    Case::new(&["gh-live", "pr", "list", "--json", "number"]).graduated(&[Feature::PrListText])
        .run().assert_clean_exec(reason(Reason::Gate(Feature::PrListJson)));
    // Any owner is served: the repo here has no hub app, and nobody asked.
    Case::new(&["gh-live", "pr", "list", "-R", "oven-sh/bun"]).exp().run().assert_served(ROWS);
}

#[test]
fn follow_needs_its_own_gate() {
    let run = Case::new(&["gh-live", "pr", "list", "--follow"]).graduated(&[Feature::PrListText]).run();
    run.assert_clean_exec(reason(Reason::Gate(Feature::FollowText)));
    assert_eq!((run.streams, run.transports), (0, 0));
    let run = Case::new(&["gh-live", "pr", "list", "--follow", "--json", "number"]).graduated(&[Feature::PrListJson, Feature::FollowText]).run();
    run.assert_clean_exec(reason(Reason::Gate(Feature::FollowJson)));
}

// --- ids ----------------------------------------------------------------------------------------------------

#[test]
fn ids_are_numbers_or_urls() {
    let run = Case::new(&["gh-live", "pr", "view", "5"]).exp().run();
    run.assert_served(ROWS);
    assert_eq!(run.calls[0]["id"], json!("5"));
    for argv in [["gh-live", "issue", "view", "x"], ["gh-live", "run", "view", "abc"], ["gh-live", "issue", "view", "#12"]] {
        Case::new(&argv).exp().run().assert_clean_exec(flag_why("<id>"));
    }
}

#[test]
fn issue_and_run_need_an_id() {
    Case::new(&["gh-live", "issue", "view"]).exp().run().assert_clean_exec(flag_why("<id>"));
    Case::new(&["gh-live", "run", "view"]).exp().run().assert_clean_exec(flag_why("<id>"));
    Case::new(&["gh-live", "run", "watch"]).exp().run().assert_clean_exec(flag_why("<id>"));
}

#[test]
fn pr_without_a_number_waits_for_no_arg_pr() {
    for argv in [vec!["gh-live", "pr", "view"], vec!["gh-live", "pr", "checks"], vec!["gh-live", "pr", "view", "my-branch"], vec!["gh-live", "pr", "checks", "feature/x"], vec!["gh-live", "pr", "view", "#12"]] {
        let run = Case::new(&argv).graduated(&[Feature::PrViewText, Feature::PrChecksText]).run();
        run.assert_clean_exec(reason(Reason::Gate(Feature::NoArgPr)));
        assert_eq!(run.transports, 0, "{argv:?}");
    }
}

#[test]
fn urls_name_their_own_repo_and_hand_the_command_the_number() {
    let run = Case::new(&["gh-live", "pr", "view", "https://github.com/o/r/pull/7"]).exp().no_repo_dir().run();
    run.assert_served(ROWS);
    assert_eq!(run.calls[0]["repo"], json!("o/r"));
    assert_eq!(run.calls[0]["id"], json!("7"));
    let run = Case::new(&["gh-live", "issue", "view", "https://github.com/o/r/issues/8?x=1#c"]).exp().no_repo_dir().run();
    assert_eq!((run.calls[0]["repo"].clone(), run.calls[0]["id"].clone()), (json!("o/r"), json!("8")));
    // gh run view/watch take a run id only (a URL becomes part of the API path and 404s): not ours.
    for sub in ["view", "watch"] {
        Case::new(&["gh-live", "run", sub, "https://github.com/o/r/actions/runs/99/"]).exp().no_repo_dir().run().assert_clean_exec(flag_why("<id>"));
    }
    // -R that agrees is fine; one that disagrees is gh's.
    Case::new(&["gh-live", "pr", "view", "https://github.com/o/r/pull/7", "-R", "O/R"]).exp().run().assert_served(ROWS);
    Case::new(&["gh-live", "pr", "view", "https://github.com/o/r/pull/7", "-R", "x/y"]).exp().run().assert_clean_exec(reason(Reason::Repo));
    // Other hosts, other shapes, wrong kind of URL.
    Case::new(&["gh-live", "pr", "view", "https://ghe.corp/o/r/pull/7"]).exp().run().assert_clean_exec(reason(Reason::Host));
    for url in ["https://github.com/o/r/issues/7", "https://github.com/o/r/pull/7/files", "https://github.com/o/r/pull/x", "ftp://github.com/o/r/pull/7", "https://github.com/o/pull/7"] {
        Case::new(&["gh-live", "pr", "view", url]).exp().run().assert_clean_exec(flag_why("<id>"));
    }
}

// --- failures after the decision: still an exec, still silent ----------------------------------------------

#[test]
fn http_errors_are_gh_s_to_report() {
    for code in [401u16, 403, 404, 429, 500, 502] {
        let run = Case::new(&["gh-live", "pr", "list"]).exp().reply(Box::new(move || Err(Fallback(Reason::Http(code))))).run();
        run.assert_clean_exec(reason(Reason::Http(code)));
        assert_eq!(run.calls.len(), 1);
    }
}

#[test]
fn a_missing_token_malformed_json_and_an_empty_list_are_gh_s() {
    let run = Case::new(&["gh-live", "pr", "list"]).exp().reply(Box::new(|| Err(Fallback(Reason::NoToken)))).run();
    run.assert_clean_exec(reason(Reason::NoToken));
    let run = Case::new(&["gh-live", "pr", "list"]).exp().reply(Box::new(|| Ok(json!({ "unexpected": true })))).run();
    run.assert_clean_exec(reason(Reason::Parse));
    let run = Case::new(&["gh-live", "pr", "list"]).exp().reply(Box::new(|| Ok(json!("not an object")))).run();
    run.assert_clean_exec(reason(Reason::Parse));
    // Empty list in text mode: gh prints "no open pull requests" itself.
    let run = Case::new(&["gh-live", "pr", "list"]).exp().reply(Box::new(|| Ok(json!({ "items": [] })))).run();
    run.assert_clean_exec(reason(Reason::Empty));
}

#[test]
fn a_panic_in_a_command_is_a_clean_fallback() {
    let run = Case::new(&["gh-live", "pr", "list", "-s", "panic"]).exp().run();
    run.assert_clean_exec(reason(Reason::Parse));
}

#[test]
fn non_utf8_arguments_are_gh_s() {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let mut c = Case::new(&["gh-live", "pr", "list"]).exp();
        c.argv.push(OsString::from_vec(vec![b'-', 0xff, 0xfe]));
        c.run().assert_clean_exec(flag_why("<non-utf8>"));
    }
}

// --- trace and secrets --------------------------------------------------------------------------------------

#[test]
fn the_trace_never_contains_secrets() {
    let env = |k: &str| match k {
        "GH_TOKEN" => Some("ghp_supersecrettoken123".to_string()),
        "GITHUB_TOKEN" => Some("gho_anothersecret456".to_string()),
        "GH_LIVE_KEY" => Some("hubkey-abcdef-0123".to_string()),
        "GHWH_KEY" => Some("short".to_string()),
        _ => None,
    };
    let s = secrets(&env);
    assert_eq!(s.len(), 4);
    for outcome in [
        Outcome::Exec(Why::Reason(Reason::Flag("ghp_supersecrettoken123".into()))),
        Outcome::Exec(Why::Reason(Reason::Flag("hubkey-abcdef-0123 and gho_anothersecret456 and short".into()))),
        Outcome::Done { code: 0, what: "cmd=pr list repo=ghp_supersecrettoken123/x".into() },
        Outcome::Native,
    ] {
        let line = redact(&outcome.describe(), &s);
        for secret in ["ghp_supersecrettoken123", "gho_anothersecret456", "hubkey-abcdef-0123", "short"] {
            assert!(!line.contains(secret), "{line}");
        }
    }
    assert_eq!(redact("a b a", &["a".to_string()]), "<redacted> b <redacted>");
    // Tiny values are not secrets worth masking (they would mangle the line).
    assert!(secrets(&|k: &str| (k == "GH_TOKEN").then(|| "x".to_string())).is_empty());
}

#[test]
fn trace_lines_name_the_route_and_the_reason() {
    assert_eq!(Outcome::Native.describe(), "route=native");
    assert_eq!(Outcome::Exec(Why::Reason(Reason::Owner)).describe(), "route=exec reason=owner");
    assert_eq!(Outcome::Exec(Why::Unmatched).describe(), "route=exec reason=unmatched");
    assert_eq!(Outcome::Exec(Why::Reason(Reason::Gate(Feature::RunWatch))).describe(), "route=exec reason=gate RunWatch");
}

#[test]
fn token_lookup_prefers_env_and_asks_gh_last() {
    let asked = Cell::new(0);
    let gh = || { asked.set(asked.get() + 1); Some("from-gh".to_string()) };
    let env = |vars: &'static [(&'static str, &'static str)]| move |k: &str| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string());
    assert_eq!(token(&env(&[("GH_TOKEN", "a"), ("GITHUB_TOKEN", "b")]), &gh), Some("a".into()));
    assert_eq!(token(&env(&[("GITHUB_TOKEN", " b \n")]), &gh), Some("b".into()));
    assert_eq!(asked.get(), 0, "gh is asked lazily");
    assert_eq!(token(&env(&[("GH_TOKEN", "")]), &gh), Some("from-gh".into()));
    assert_eq!(asked.get(), 1);
    assert_eq!(token(&env(&[]), &|| None), None);
}

#[test]
fn watch_commands_without_a_wake_spec_are_gh_s() {
    // RUN_WATCH is watchable in this test; PR_CHECKS --watch is not, so it must fall back before any fetch.
    let run = Case::new(&["gh-live", "pr", "checks", "5", "--watch"]).exp().run();
    run.assert_clean_exec(flag_why("watch"));
    assert_eq!(run.transports, 0);
}
