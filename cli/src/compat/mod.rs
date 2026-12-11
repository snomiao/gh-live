//! gh-compatible fast commands: the dispatcher and everything it needs.
//!
//! Lane B. `try_dispatch` is the first line of `main()`: mode detection (shim / extension / direct), the
//! classification pipeline of spec 2.1, `fast_owner`, serve-or-exec, `GH_LIVE_TRACE`. It must stay a pure argv
//! check (no config read, runtime or network) before the exec for non-matching commands.
//! The skeleton version returns `None` for everything, so `main` carries on with clap and `External` execs gh.
#![allow(dead_code)] // skeleton: remove once the dispatcher uses everything below

pub mod args;
pub mod gate;
pub mod realgh;
pub mod registry;
pub mod repo;
pub mod shim;
pub mod types;

use std::ffi::OsString;

/// Decide whether this invocation is a gh-compatible command and serve it. `Some(code)` means exit with it;
/// `None` means continue to clap. Skeleton: always `None`.
pub fn try_dispatch(args: impl IntoIterator<Item = OsString>) -> Option<i32> {
    let _ = args;
    None
}

/// Whether the owner has a GitHub App on the hub (`config.json` `apps[].owner`, case-insensitive). It decides
/// only whether a watch subscribes to the hub stream; one-shot commands are served for any readable repo.
pub fn fast_owner(owner: &str) -> bool {
    let owner = owner.to_ascii_lowercase();
    crate::hubstream::config_owners().contains(&owner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skeleton_dispatch_never_serves() {
        for argv in [vec!["gh-live", "pr", "list"], vec!["gh", "run", "view", "1"], vec!["gh-live"]] {
            assert_eq!(try_dispatch(argv.into_iter().map(OsString::from)), None);
        }
    }
}
