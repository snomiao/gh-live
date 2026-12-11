//! `pub static CHECKS`: `pr checks` (spec 4.5). Bucket mapping, exit codes and the row comparator ported from `pkg/cmd/pr/checks` at the 2.102.0 tag.
//!
//! Lane E. The skeleton gives every command a stub that falls back to gh (`parse` returns `Fallback(Todo)`),
//! with `feature` already right for text vs `--json`. Replace the stub bodies; keep the statics' names.
use crate::compat::types::{Change, Clock, Command, Fallback, Feature, Out, Parsed, Reason, Repo, Res, Snapshot, Transport, WakeSpec};

/// `gh pr checks <number|url>`: one GraphQL call on the head commit, `--watch` through `live::join`.
pub struct PrChecks;

/// The `pr checks` command, registered in `compat/registry.rs`.
pub static CHECKS: PrChecks = PrChecks;

impl Command for PrChecks {
    fn feature(&self, p: &Parsed) -> Feature {
        if p.watch { Feature::PrChecksWatch } else if p.json.is_some() { Feature::PrChecksJson } else { Feature::PrChecksText }
    }

    fn parse(&self, argv: &[String]) -> Res<Parsed> {
        let _ = argv;
        Err(Fallback(Reason::Todo("pr checks parse")))
    }

    fn fetch(&self, t: &dyn Transport, c: &dyn Clock, p: &Parsed, repo: &Repo) -> Res<Snapshot> {
        let _ = (t, c, p, repo);
        Err(Fallback(Reason::Todo("pr checks fetch")))
    }

    fn render(&self, s: &Snapshot, p: &Parsed, c: &dyn Clock) -> Res<Out> {
        let _ = (s, p, c);
        Err(Fallback(Reason::Todo("pr checks render")))
    }

    fn wake(&self, p: &Parsed, repo: &Repo) -> Option<WakeSpec> {
        let _ = (p, repo);
        None
    }

    fn diff(&self, prev: &Snapshot, next: &Snapshot, p: &Parsed) -> Vec<Change> {
        let _ = (prev, next, p);
        Vec::new()
    }

    fn is_pending(&self, s: &Snapshot) -> bool {
        let _ = s;
        false
    }
}
