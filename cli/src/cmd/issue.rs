//! `pub static LIST`, `VIEW`: `issue list` (spec 4.2) and `issue view` (spec 4.4).
//!
//! Lane D. The skeleton gives every command a stub that falls back to gh (`parse` returns `Fallback(Todo)`),
//! with `feature` already right for text vs `--json`. Replace the stub bodies; keep the statics' names.
use crate::compat::types::{Change, Clock, Command, Fallback, Feature, Out, Parsed, Reason, Repo, Res, Snapshot, Transport, WakeSpec};

/// `gh issue list`: one GraphQL call, tab text or `--json`, plus `--follow`.
pub struct IssueList;

/// The `issue list` command, registered in `compat/registry.rs`.
pub static LIST: IssueList = IssueList;

impl Command for IssueList {
    fn feature(&self, p: &Parsed) -> Feature {
        if p.json.is_some() { Feature::IssueListJson } else { Feature::IssueListText }
    }

    fn parse(&self, argv: &[String]) -> Res<Parsed> {
        let _ = argv;
        Err(Fallback(Reason::Todo("issue list parse")))
    }

    fn fetch(&self, t: &dyn Transport, c: &dyn Clock, p: &Parsed, repo: &Repo) -> Res<Snapshot> {
        let _ = (t, c, p, repo);
        Err(Fallback(Reason::Todo("issue list fetch")))
    }

    fn render(&self, s: &Snapshot, p: &Parsed, c: &dyn Clock) -> Res<Out> {
        let _ = (s, p, c);
        Err(Fallback(Reason::Todo("issue list render")))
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

/// `gh issue view <number|url>`: one GraphQL call.
pub struct IssueView;

/// The `issue view` command, registered in `compat/registry.rs`.
pub static VIEW: IssueView = IssueView;

impl Command for IssueView {
    fn feature(&self, p: &Parsed) -> Feature {
        if p.json.is_some() { Feature::IssueViewJson } else { Feature::IssueViewText }
    }

    fn parse(&self, argv: &[String]) -> Res<Parsed> {
        let _ = argv;
        Err(Fallback(Reason::Todo("issue view parse")))
    }

    fn fetch(&self, t: &dyn Transport, c: &dyn Clock, p: &Parsed, repo: &Repo) -> Res<Snapshot> {
        let _ = (t, c, p, repo);
        Err(Fallback(Reason::Todo("issue view fetch")))
    }

    fn render(&self, s: &Snapshot, p: &Parsed, c: &dyn Clock) -> Res<Out> {
        let _ = (s, p, c);
        Err(Fallback(Reason::Todo("issue view render")))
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
