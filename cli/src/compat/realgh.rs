//! Locating and exec'ing the real gh.
//!
//! Lane B. `find_real_gh()` order: `$GH_PATH` (gh sets it for extensions), `$GH_LIVE_REAL_GH`, then the first `gh`
//! on PATH that is not this executable. "Not this executable" means a different canonical path and, on unix, a
//! different (device, inode), so a symlink or a hard link shim is skipped. `exec_passthrough(argv) -> !` execs it
//! (unix `exec`; Windows spawn, wait, exit with the child's code) with `GH_LIVE_ACTIVE` raised by one.
//! Recursion guard: GH_LIVE_ACTIVE counts how deep we are; past `MAX_DEPTH` (a shim that finds itself, for
//! example a copied shim on Windows) it prints "gh-live: cannot find real gh" and exits 1 instead of looping.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// How many nested exec hops through gh-live are tolerated before we assume a loop.
const MAX_DEPTH: u32 = 4;

/// The real gh, or None. Consumed by `exec_passthrough` and by `gh auth token` (lazy token lookup).
pub fn find_real_gh() -> Option<PathBuf> {
    let me = std::env::current_exe().ok();
    find_in(&|k| std::env::var_os(k), me.as_deref())
}

/// `find_real_gh` with the environment and "this executable" passed in (for tests).
pub fn find_in(env: &dyn Fn(&str) -> Option<OsString>, me: Option<&Path>) -> Option<PathBuf> {
    for var in ["GH_PATH", "GH_LIVE_REAL_GH"] {
        if let Some(p) = env(var).filter(|v| !v.is_empty()).map(PathBuf::from) {
            if usable(&p) && is_other(&p, me) { return Some(p); }
        }
    }
    let path = env("PATH")?;
    std::env::split_paths(&path)
        .filter(|dir| !dir.as_os_str().is_empty())
        .flat_map(|dir| candidates(&dir))
        .find(|p| usable(p) && is_other(p, me))
}

/// A regular file the shell could run: on unix at least one execute bit, because a non-executable `gh` earlier on
/// PATH is skipped by the shell, which then runs the next one.
fn usable(p: &Path) -> bool {
    p.is_file() && has_exec_bit(p)
}

#[cfg(unix)]
fn has_exec_bit(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn has_exec_bit(_: &Path) -> bool { true }

/// `gh` (and `gh.exe` on Windows) inside a directory.
fn candidates(dir: &Path) -> Vec<PathBuf> {
    let mut v = vec![dir.join("gh")];
    if cfg!(windows) { v.push(dir.join("gh.exe")); }
    v
}

/// Whether `p` is a different file from this executable. A path that cannot be resolved is never chosen.
fn is_other(p: &Path, me: Option<&Path>) -> bool {
    let Ok(c) = p.canonicalize() else { return false };
    let Some(me) = me else { return true };
    let me_c = me.canonicalize().unwrap_or_else(|_| me.to_path_buf());
    c != me_c && !same_file(&c, &me_c)
}

#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_file(_: &Path, _: &Path) -> bool { false }

/// The nesting depth recorded in `GH_LIVE_ACTIVE` (unset is 0; any non-number counts as 1).
pub fn depth_of(value: Option<&OsStr>) -> u32 {
    match value.and_then(OsStr::to_str) {
        None | Some("") => 0,
        Some(v) => v.trim().parse::<u32>().unwrap_or(1).max(1),
    }
}

/// Replace this process with the real gh (`argv` is everything after the program name). Never returns.
pub fn exec_passthrough(argv: &[OsString]) -> ! {
    let depth = depth_of(std::env::var_os("GH_LIVE_ACTIVE").as_deref());
    let found = if depth >= MAX_DEPTH { None } else { find_real_gh() };
    let Some(gh) = found else {
        eprintln!("gh-live: cannot find real gh");
        std::process::exit(1);
    };
    let mut cmd = std::process::Command::new(&gh);
    cmd.args(argv).env("GH_LIVE_ACTIVE", (depth + 1).to_string());
    run(cmd, gh.as_os_str())
}

#[cfg(unix)]
fn run(mut cmd: std::process::Command, gh: &OsStr) -> ! {
    use std::os::unix::process::CommandExt;
    let err = cmd.exec(); // only returns on failure
    eprintln!("gh-live: cannot run {}: {err}", gh.to_string_lossy());
    std::process::exit(1);
}

#[cfg(not(unix))]
fn run(mut cmd: std::process::Command, gh: &OsStr) -> ! {
    match cmd.status() {
        Ok(s) => std::process::exit(s.code().unwrap_or(1)),
        Err(err) => {
            eprintln!("gh-live: cannot run {}: {err}", gh.to_string_lossy());
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compat::testutil::{executable, TempDir};

    fn env_of(vars: Vec<(&'static str, OsString)>) -> impl Fn(&str) -> Option<OsString> {
        move |k| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone())
    }

    fn path_of(dirs: &[&Path]) -> OsString { std::env::join_paths(dirs).unwrap() }

    #[test]
    fn this_executable_is_not_the_real_gh() {
        let me = std::env::current_exe().unwrap().canonicalize().unwrap();
        assert!(!is_other(&me, Some(&me)));
        assert!(!is_other(Path::new("/definitely/not/here"), Some(&me)), "a missing file is never chosen");
    }

    #[test]
    fn path_search_skips_a_symlink_shim_to_ourselves() {
        let tmp = TempDir::new("realgh-skip");
        let me = tmp.path().join("bin-live/gh-live");
        executable(&me, "#!/bin/sh\n");
        let shim_dir = tmp.path().join("shim");
        std::fs::create_dir_all(&shim_dir).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&me, shim_dir.join("gh")).unwrap();
        let real = tmp.path().join("real/gh");
        executable(&real, "#!/bin/sh\n");
        let env = env_of(vec![("PATH", path_of(&[&shim_dir, real.parent().unwrap()]))]);
        let found = find_in(&env, Some(&me));
        assert_eq!(found.as_deref(), Some(real.as_path()));
    }

    #[cfg(unix)]
    #[test]
    fn a_hard_linked_shim_is_skipped_too() {
        let tmp = TempDir::new("realgh-hardlink");
        let me = tmp.path().join("live/gh-live");
        executable(&me, "#!/bin/sh\n");
        let shim_dir = tmp.path().join("shim");
        std::fs::create_dir_all(&shim_dir).unwrap();
        std::fs::hard_link(&me, shim_dir.join("gh")).unwrap();
        let env = env_of(vec![("PATH", path_of(&[&shim_dir]))]);
        assert_eq!(find_in(&env, Some(&me)), None, "only ourselves on PATH: no real gh");
    }

    #[test]
    fn gh_path_comes_first_then_gh_live_real_gh_then_path() {
        let tmp = TempDir::new("realgh-order");
        let me = tmp.path().join("me/gh-live");
        executable(&me, "#!/bin/sh\n");
        let (a, b, c) = (tmp.path().join("a/gh"), tmp.path().join("b/gh"), tmp.path().join("c/gh"));
        for p in [&a, &b, &c] { executable(p, "#!/bin/sh\n"); }
        let env = env_of(vec![("GH_PATH", a.clone().into()), ("GH_LIVE_REAL_GH", b.clone().into()), ("PATH", path_of(&[c.parent().unwrap()]))]);
        assert_eq!(find_in(&env, Some(&me)).as_deref(), Some(a.as_path()));
        let env = env_of(vec![("GH_LIVE_REAL_GH", b.clone().into()), ("PATH", path_of(&[c.parent().unwrap()]))]);
        assert_eq!(find_in(&env, Some(&me)).as_deref(), Some(b.as_path()));
        let env = env_of(vec![("PATH", path_of(&[c.parent().unwrap()]))]);
        assert_eq!(find_in(&env, Some(&me)).as_deref(), Some(c.as_path()));
    }

    #[test]
    fn a_self_target_is_refused_and_the_search_goes_on() {
        let tmp = TempDir::new("realgh-self");
        let me = tmp.path().join("me/gh-live");
        executable(&me, "#!/bin/sh\n");
        let real = tmp.path().join("real/gh");
        executable(&real, "#!/bin/sh\n");
        let env = env_of(vec![("GH_PATH", me.clone().into()), ("GH_LIVE_REAL_GH", me.clone().into()), ("PATH", path_of(&[real.parent().unwrap()]))]);
        assert_eq!(find_in(&env, Some(&me)).as_deref(), Some(real.as_path()));
        let env = env_of(vec![("GH_PATH", me.clone().into()), ("PATH", OsString::new())]);
        assert_eq!(find_in(&env, Some(&me)), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_non_executable_gh_is_skipped_like_the_shell_does() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new("realgh-noexec");
        let me = tmp.path().join("me/gh-live");
        executable(&me, "#!/bin/sh\n");
        let plain = tmp.path().join("plain/gh");
        executable(&plain, "#!/bin/sh\n");
        std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).unwrap();
        let real = tmp.path().join("real/gh");
        executable(&real, "#!/bin/sh\n");
        let env = env_of(vec![("PATH", path_of(&[plain.parent().unwrap(), real.parent().unwrap()]))]);
        assert_eq!(find_in(&env, Some(&me)).as_deref(), Some(real.as_path()));
        let env = env_of(vec![("GH_PATH", plain.clone().into()), ("PATH", path_of(&[real.parent().unwrap()]))]);
        assert_eq!(find_in(&env, Some(&me)).as_deref(), Some(real.as_path()));
    }

    #[test]
    fn missing_or_empty_settings_are_ignored() {
        let tmp = TempDir::new("realgh-missing");
        let me = tmp.path().join("me/gh-live");
        executable(&me, "#!/bin/sh\n");
        let env = env_of(vec![("GH_PATH", "/no/such/gh".into()), ("GH_LIVE_REAL_GH", "".into())]);
        assert_eq!(find_in(&env, Some(&me)), None);
    }

    #[test]
    fn depth_counts_nested_hops() {
        assert_eq!(depth_of(None), 0);
        assert_eq!(depth_of(Some(OsStr::new(""))), 0);
        assert_eq!(depth_of(Some(OsStr::new("1"))), 1);
        assert_eq!(depth_of(Some(OsStr::new("3"))), 3);
        assert_eq!(depth_of(Some(OsStr::new("yes"))), 1);
        assert_eq!(depth_of(Some(OsStr::new("0"))), 1, "0 is not unset: something set it");
    }
}
