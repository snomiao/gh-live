//! Repo resolution without spawning git.
//!
//! Lane B. `resolve(raw, env, cwd)`: `-R/--repo`, then `GH_REPO`, then `.git/config`. Reads `.git/config` directly;
//! handles worktree `.git` files and commondir, ssh and https remotes, case-insensitive. `gh-resolved=base` on a
//! remote wins; otherwise exactly one distinct github.com repo among the remotes is required, else
//! `Fallback(Repo)`. A non-github.com host is `Fallback(Host)`. `current_branch()` reads HEAD (for 0.5.1 `NoArgPr`).
//! The skeleton only has the signatures; every function falls back or returns None.

use super::types::{Fallback, Raw, Reason, Repo, Res};
use std::path::Path;

/// Resolve the repo for this invocation. `env` looks up an environment variable (injected for tests).
/// Skeleton stub: `Fallback(Repo)`.
pub fn resolve(raw: &Raw, env: &dyn Fn(&str) -> Option<String>, cwd: &Path) -> Res<Repo> {
    let _ = (raw, env, cwd);
    Err(Fallback(Reason::Todo("repo::resolve")))
}

/// The branch HEAD points at in the repo containing `cwd`, or None (detached HEAD, no repo). Skeleton stub: None.
pub fn current_branch(cwd: &Path) -> Option<String> {
    let _ = cwd;
    None
}
