//! `gh-live shim install|uninstall|status`.
//!
//! Lane B. `install [dir]` creates a `gh` symlink to this binary (default `~/.gh-live/bin`), prints the PATH line to
//! add and never edits shell rc files; `uninstall` removes it; `status` shows where it is and whether PATH finds it
//! first. Each returns the process exit code. The skeleton versions print a note and return 1.

use std::path::Path;

fn not_yet(what: &str) -> i32 {
    eprintln!("gh-live: shim {what} is not implemented yet");
    1
}

/// `gh-live shim install [dir]`. Skeleton stub.
pub fn install(dir: Option<&Path>) -> i32 {
    let _ = dir;
    not_yet("install")
}

/// `gh-live shim uninstall [dir]`. Skeleton stub.
pub fn uninstall(dir: Option<&Path>) -> i32 {
    let _ = dir;
    not_yet("uninstall")
}

/// `gh-live shim status [dir]`. Skeleton stub.
pub fn status(dir: Option<&Path>) -> i32 {
    let _ = dir;
    not_yet("status")
}
