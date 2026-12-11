//! Locating and exec'ing the real gh.
//!
//! Lane B. `find_real_gh()` (order: `$GH_PATH`, `$GH_LIVE_REAL_GH`, the first `gh` on PATH whose canonical path
//! differs from `current_exe()`), `exec_passthrough(argv) -> !` and the recursion guard (never loop; if the target
//! is ourselves print "gh-live: cannot find real gh" and exit 1). Sets `GH_LIVE_ACTIVE=1` in the child. On unix it
//! execs; on Windows it spawns, waits and exits with the child's code.
//! The skeleton does the basic version of all of that; lane B adds the tests of spec 7.1 item 5 and hardens it.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// The real gh, or None. Consumed by `exec_passthrough` and by `gh auth token` (lazy token lookup).
pub fn find_real_gh() -> Option<PathBuf> {
    let me = std::env::current_exe().ok().and_then(|p| p.canonicalize().ok());
    for var in ["GH_PATH", "GH_LIVE_REAL_GH"] {
        if let Some(p) = std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from) {
            if is_other(&p, me.as_deref()) { return Some(p); }
        }
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .flat_map(|dir| candidates(&dir))
        .find(|p| p.is_file() && is_other(p, me.as_deref()))
}

/// `gh` (and `gh.exe` on Windows) inside a directory.
fn candidates(dir: &Path) -> Vec<PathBuf> {
    let mut v = vec![dir.join("gh")];
    if cfg!(windows) { v.push(dir.join("gh.exe")); }
    v
}

/// Whether `p` is a different file from this executable.
fn is_other(p: &Path, me: Option<&Path>) -> bool {
    match (p.canonicalize().ok(), me) {
        (Some(c), Some(me)) => c != me,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// Replace this process with the real gh (`argv` is everything after the program name). Never returns.
pub fn exec_passthrough(argv: &[OsString]) -> ! {
    let Some(gh) = find_real_gh() else {
        eprintln!("gh-live: cannot find real gh");
        std::process::exit(1);
    };
    let mut cmd = std::process::Command::new(&gh);
    cmd.args(argv).env("GH_LIVE_ACTIVE", "1");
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

    #[test]
    fn this_executable_is_not_the_real_gh() {
        let me = std::env::current_exe().unwrap().canonicalize().unwrap();
        assert!(!is_other(&me, Some(&me)));
        assert!(!is_other(Path::new("/definitely/not/here"), Some(&me)), "a missing file is never chosen");
    }
}
