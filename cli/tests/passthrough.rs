//! Binary-level passthrough tests (spec 7.2): the real `gh-live` binary, a fake gh (`tests/fixtures/fake-gh.sh`)
//! and no network. They prove the exec contract: the fake receives the identical argv, gh-live exits with the fake's
//! code, nothing is printed before the exec, and nothing loops. Why a command is not served is tested in process
//! (`src/compat/tests.rs`, with a test-only command), because the eight real commands are still stubs here.
#![cfg(unix)]

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_gh-live");
const FAKE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-gh.sh");
const SECRET_TOKEN: &str = "ghp_test_token_0123456789";
const SECRET_KEY: &str = "hubkey_test_9876543210";

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Tmp(PathBuf);

impl Tmp {
    fn new(label: &str) -> Tmp {
        let dir = std::env::temp_dir().join(format!("gh-live-it-{}-{}-{label}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        std::fs::create_dir_all(&dir).unwrap();
        Tmp(dir.canonicalize().unwrap())
    }
}

impl Drop for Tmp {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
}

/// A command with a clean environment: no config, no tokens, a throwaway HOME, no hub.
fn base(bin: &Path, home: &Path) -> Command {
    let mut c = Command::new(bin);
    c.env_clear().env("HOME", home).env("PATH", "/usr/bin:/bin").env("GH_LIVE_REAL_GH", FAKE).current_dir(home);
    c
}

fn run(mut c: Command) -> Output {
    let start = Instant::now();
    let out = c.output().expect("spawn gh-live");
    assert!(start.elapsed() < Duration::from_secs(20), "a loop would take forever");
    out
}

/// What the fake prints for these args (with the recursion marker `active`).
fn fake_stdout(args: &[&str], active: &str) -> String {
    let mut s = format!("fake-gh argc={}\n", args.len());
    for a in args { s.push_str(&format!("arg={a}\n")); }
    s.push_str(&format!("active={active}\n"));
    s
}

fn code(o: &Output) -> i32 { o.status.code().expect("exit code") }

fn text(b: &[u8]) -> String { String::from_utf8_lossy(b).to_string() }

fn shim_dir(tmp: &Tmp) -> PathBuf {
    let dir = tmp.0.join("shim");
    std::fs::create_dir_all(&dir).unwrap();
    std::os::unix::fs::symlink(BIN, dir.join("gh")).unwrap();
    dir
}

/// Arguments and extra environment of one invocation.
type Case<'a> = (&'a [&'a str], &'a [(&'a str, &'a str)]);

#[test]
fn passthrough_cases_reach_the_fake_with_identical_argv_and_exit_code() {
    // Each of these takes the passthrough route for a different reason in the real dispatcher (unknown flag, other
    // host, other owner, -q, -w, gated, ...); here the contract is the same for all of them.
    let cases: &[Case] = &[
        (&["pr", "list", "--bogus"], &[]),
        (&["pr", "list", "-R", "oven-sh/bun"], &[("GH_LIVE_EXPERIMENTAL", "1")]),
        (&["pr", "list", "-R", "snomiao/otoji", "-q", ".[0]"], &[("GH_LIVE_EXPERIMENTAL", "1")]),
        (&["pr", "list", "-w"], &[]),
        (&["pr", "list"], &[("GH_HOST", "ghe.example.com")]),
        (&["pr", "list", "-R", "snomiao/otoji"], &[]),
        (&["pr", "list", "-R", "snomiao/otoji"], &[("GH_LIVE_EXPERIMENTAL", "1")]),
        (&["issue", "list", "-R", "snomiao/otoji", "--json", "number,nope"], &[("GH_LIVE_EXPERIMENTAL", "1")]),
        (&["run", "view"], &[("GH_LIVE_EXPERIMENTAL", "1")]),
        (&["run", "view", "123", "--log"], &[("GH_LIVE_EXPERIMENTAL", "1")]),
        (&["pr", "checks", "--required"], &[("GH_LIVE_EXPERIMENTAL", "1")]),
        (&["pr", "view", "5", "--comments"], &[("GH_LIVE_EXPERIMENTAL", "1")]),
        (&["pr", "list", "--", "-L", "weird arg"], &[]),
        (&["pr", "list", "-R", "snomiao/otoji"], &[("GH_LIVE_DISABLE", "1")]),
        (&["pr", "list", "-R", "snomiao/otoji"], &[("GH_LIVE_FAST", "0")]),
        (&["pr", "list", "-R", "snomiao/otoji"], &[("GH_FORCE_TTY", "1")]),
    ];
    for (args, env) in cases {
        for exit in [0, 1, 2, 4, 8, 42] {
            let tmp = Tmp::new("pt");
            let mut c = base(Path::new(BIN), &tmp.0);
            c.args(*args).env("FAKE_GH_EXIT", exit.to_string());
            for (k, v) in *env { c.env(k, v); }
            let o = run(c);
            let label = format!("{args:?} {env:?} exit={exit}");
            assert_eq!(text(&o.stdout), fake_stdout(args, "1"), "{label}");
            assert_eq!(text(&o.stderr), "fake-gh-stderr\n", "{label}: nothing but gh's own stderr");
            assert_eq!(code(&o), exit, "{label}");
        }
    }
}

#[test]
fn a_typo_or_any_other_gh_command_is_gh_s_in_direct_mode() {
    for args in [&["tial"][..], &["repo", "view", "-R", "snomiao/otoji"], &["auth", "status"], &["api", "/user", "-q", ".login"]] {
        let tmp = Tmp::new("direct");
        let mut c = base(Path::new(BIN), &tmp.0);
        c.args(args).env("FAKE_GH_EXIT", "3");
        let o = run(c);
        assert_eq!(text(&o.stdout), fake_stdout(args, "1"), "{args:?}");
        assert_eq!(code(&o), 3);
    }
}

#[test]
fn non_utf8_arguments_reach_gh_byte_for_byte() {
    let tmp = Tmp::new("bytes");
    let mut c = base(Path::new(BIN), &tmp.0);
    c.arg("pr").arg("list").arg(OsString::from_vec(vec![b'-', b'x', 0xff, 0xfe]));
    let o = run(c);
    let mut expected = b"fake-gh argc=3\narg=pr\narg=list\narg=-x".to_vec();
    expected.extend([0xff, 0xfe]);
    expected.extend(b"\nactive=1\n");
    assert_eq!(o.stdout, expected);
}

#[test]
fn shim_mode_serves_pr_issue_run_and_execs_everything_else() {
    let tmp = Tmp::new("shim");
    let dir = shim_dir(&tmp);
    let real_dir = tmp.0.join("real");
    std::fs::create_dir_all(&real_dir).unwrap();
    std::os::unix::fs::symlink(FAKE, real_dir.join("gh")).unwrap();
    let path = std::env::join_paths([&dir, &real_dir, Path::new("/usr/bin"), Path::new("/bin")]).unwrap();
    for args in [&["auth", "status"][..], &["auth", "git-credential", "get"], &["--version"], &["repo", "view"], &["pr", "create", "--fill"], &["pr", "list", "-R", "a/b"], &["status"]] {
        // No GH_LIVE_REAL_GH: the shim must find the fake through PATH, skipping itself.
        let mut c = Command::new(dir.join("gh"));
        c.env_clear().env("HOME", &tmp.0).env("PATH", &path).args(args).env("FAKE_GH_EXIT", "5").current_dir(&tmp.0);
        let o = run(c);
        assert_eq!(text(&o.stdout), fake_stdout(args, "1"), "{args:?}");
        assert_eq!(code(&o), 5, "{args:?}");
    }
}

#[test]
fn shim_with_no_real_gh_stops_instead_of_looping() {
    let tmp = Tmp::new("noreal");
    let dir = shim_dir(&tmp);
    let mut c = Command::new(dir.join("gh"));
    c.env_clear().env("HOME", &tmp.0).env("PATH", &dir).args(["pr", "list"]).current_dir(&tmp.0);
    let o = run(c);
    assert_eq!(code(&o), 1);
    assert_eq!(text(&o.stderr), "gh-live: cannot find real gh\n");
    assert_eq!(text(&o.stdout), "");
    // A target that is the shim itself is refused too.
    let mut c = Command::new(dir.join("gh"));
    c.env_clear().env("HOME", &tmp.0).env("PATH", &dir).env("GH_PATH", dir.join("gh")).env("GH_LIVE_REAL_GH", BIN).args(["auth", "status"]);
    let o = run(c);
    assert_eq!((code(&o), text(&o.stderr).as_str()), (1, "gh-live: cannot find real gh\n"));
}

#[test]
fn gh_path_and_gh_live_real_gh_are_honored_and_the_marker_counts_hops() {
    let tmp = Tmp::new("order");
    // GH_PATH (set by gh for extensions) wins over GH_LIVE_REAL_GH.
    let other = tmp.0.join("other-gh");
    std::fs::write(&other, "#!/bin/sh\necho other-gh\n").unwrap();
    std::fs::set_permissions(&other, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let mut c = base(Path::new(BIN), &tmp.0);
    c.args(["repo", "view"]).env("GH_PATH", FAKE).env("GH_LIVE_REAL_GH", &other);
    assert_eq!(text(&run(c).stdout), fake_stdout(&["repo", "view"], "1"));
    // Each hop through gh-live raises the marker; at depth 4 we refuse.
    for (depth, expect) in [("1", "2"), ("3", "4")] {
        let mut c = base(Path::new(BIN), &tmp.0);
        c.args(["repo", "view"]).env("GH_LIVE_ACTIVE", depth);
        assert_eq!(text(&run(c).stdout), fake_stdout(&["repo", "view"], expect));
    }
    let mut c = base(Path::new(BIN), &tmp.0);
    c.args(["repo", "view"]).env("GH_LIVE_ACTIVE", "4");
    let o = run(c);
    assert_eq!((code(&o), text(&o.stderr).as_str(), text(&o.stdout).as_str()), (1, "gh-live: cannot find real gh\n", ""));
}

#[test]
fn nested_invocations_never_serve() {
    // Started by gh itself (GH_LIVE_ACTIVE set): straight to gh, even for a command we would serve.
    let tmp = Tmp::new("nested");
    let mut c = base(Path::new(BIN), &tmp.0);
    c.args(["pr", "list", "-R", "a/b"]).env("GH_LIVE_ACTIVE", "1").env("GH_LIVE_EXPERIMENTAL", "1");
    assert_eq!(text(&run(c).stdout), fake_stdout(&["pr", "list", "-R", "a/b"], "2"));
}

#[test]
fn native_commands_are_not_gh_s() {
    let tmp = Tmp::new("native");
    let o = run({ let mut c = base(Path::new(BIN), &tmp.0); c.arg("--version"); c });
    assert!(text(&o.stdout).starts_with("gh-live "), "{}", text(&o.stdout));
    assert_eq!(code(&o), 0);
    // `tail` without a hub is gh-live's own error (and the fake is never started).
    let o = run({ let mut c = base(Path::new(BIN), &tmp.0); c.args(["tail"]).env("FAKE_GH_EXIT", "9"); c });
    assert_eq!(code(&o), 1);
    assert!(text(&o.stderr).contains("no hub configured"), "{}", text(&o.stderr));
    assert!(!text(&o.stdout).contains("fake-gh"));
    // Extension mode: a native name still wins.
    let o = run({ let mut c = base(Path::new(BIN), &tmp.0); c.arg("--version").env("GH_EXTENSION", "1"); c });
    assert!(text(&o.stdout).starts_with("gh-live "));
    // Extension mode: gh commands that are not ours go to gh via GH_PATH.
    let o = run({ let mut c = base(Path::new(BIN), &tmp.0); c.args(["repo", "view"]).env("GH_EXTENSION", "1").env("GH_PATH", FAKE).env_remove("GH_LIVE_REAL_GH"); c });
    assert_eq!(text(&o.stdout), fake_stdout(&["repo", "view"], "1"));
}

#[test]
fn the_trace_names_the_route_and_leaks_no_secrets() {
    let tmp = Tmp::new("trace");
    for args in [&["pr", "list", "--bogus=ghp_test_token_0123456789"][..], &["pr", "list", "-R", "a/b"], &["repo", "view"], &["--version"]] {
        let mut c = base(Path::new(BIN), &tmp.0);
        c.args(args).env("GH_LIVE_TRACE", "1").env("GH_TOKEN", SECRET_TOKEN).env("GITHUB_TOKEN", SECRET_TOKEN)
            .env("GH_LIVE_KEY", SECRET_KEY).env("GH_LIVE_URL", "https://hub.example.invalid");
        let o = run(c);
        let (out, err) = (text(&o.stdout), text(&o.stderr));
        assert!(err.contains("gh-live: route="), "{args:?}: {err}");
        for secret in [SECRET_TOKEN, SECRET_KEY] {
            assert!(!err.contains(secret), "{args:?}: stderr leaks a secret: {err}");
            // gh's own argv echo is the fake's doing (the test passed the token in an argument); our own output has none.
            if !args.iter().any(|a| a.contains(secret)) { assert!(!out.contains(secret), "{args:?}: stdout leaks a secret"); }
        }
    }
    // The trace reasons.
    let mut c = base(Path::new(BIN), &tmp.0);
    c.args(["pr", "list", "--bogus"]).env("GH_LIVE_TRACE", "1");
    // (The reason is `flag --bogus` once the commands parse; with the skeleton stubs it is a Todo.)
    assert!(text(&run(c).stderr).contains("route=exec reason="));
    let mut c = base(Path::new(BIN), &tmp.0);
    c.arg("--version").env("GH_LIVE_TRACE", "1");
    assert!(text(&run(c).stderr).contains("route=native"));
}

#[test]
fn dispatch_overhead_for_a_non_matching_command_is_small() {
    // exec of a no-op gh: process start plus the argv check. A generous bound (5 ms is the goal; CI machines vary).
    let tmp = Tmp::new("speed");
    let mut best = Duration::MAX;
    for _ in 0..10 {
        let mut c = base(Path::new(BIN), &tmp.0);
        c.args(["auth", "status"]);
        let start = Instant::now();
        let o = c.output().unwrap();
        best = best.min(start.elapsed());
        assert_eq!(code(&o), 0);
    }
    assert!(best < Duration::from_millis(250), "best of 10: {best:?}");
}
