//! The served commands, one unit struct per command implementing `compat::types::Command`.
//!
//! Lane D owns `pr.rs` and `issue.rs`, lane E owns `run.rs` and `checks.rs`. They are registered in
//! `compat/registry.rs` (already complete), so nothing else needs editing to add a command's body.
#![allow(dead_code)] // skeleton: remove once the commands are wired

pub mod checks;
pub mod issue;
pub mod pr;
pub mod run;
