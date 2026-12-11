//! The single place where commands are registered.
//!
//! Lane B. One line per command, already present for all eight, so no lane edits this file. The command statics
//! are unit structs in `cmd/*`; their bodies are stubs until the owning lane fills them in.

use super::types::Command;
use crate::cmd;

/// The command for `gh <group> <sub>`, if we know it.
pub fn lookup(group: &str, sub: &str) -> Option<&'static dyn Command> {
    let command: &'static dyn Command = match (group, sub) {
        ("pr", "list") => &cmd::pr::LIST,
        ("pr", "view") => &cmd::pr::VIEW,
        ("pr", "checks") => &cmd::checks::CHECKS,
        ("issue", "list") => &cmd::issue::LIST,
        ("issue", "view") => &cmd::issue::VIEW,
        ("run", "list") => &cmd::run::LIST,
        ("run", "view") => &cmd::run::VIEW,
        ("run", "watch") => &cmd::run::WATCH,
        _ => return None,
    };
    Some(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_eight_commands_are_registered() {
        for (g, s) in [("pr", "list"), ("pr", "view"), ("pr", "checks"), ("issue", "list"), ("issue", "view"),
                       ("run", "list"), ("run", "view"), ("run", "watch")] {
            assert!(lookup(g, s).is_some(), "{g} {s}");
        }
        for (g, s) in [("pr", "create"), ("repo", "view"), ("issue", "checks"), ("run", "rerun"), ("", "")] {
            assert!(lookup(g, s).is_none(), "{g} {s}");
        }
    }
}
