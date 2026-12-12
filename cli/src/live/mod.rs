//! Watch and follow: the snapshot+stream algorithm (spec 2.3), its keyed diff, and the stream feeding it.
//! Lane G owns `join.rs` and `diff.rs`. The skeleton has the signatures.
#![allow(dead_code)] // skeleton: remove once the watch commands use everything below

pub mod diff;
pub mod join;
