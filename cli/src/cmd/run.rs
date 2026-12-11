//! `pub static LIST`, `VIEW`, `WATCH`: `run list` (4.6), `run view` (4.7), `run watch` (4.8). REST `actions/runs`, `runs/{id}`, `runs/{id}/jobs?per_page=100`, annotations.
//!
//! Lane E. The skeleton gives every command a stub that falls back to gh (`parse` returns `Fallback(Todo)`),
//! with `feature` already right for text vs `--json`. Replace the stub bodies; keep the statics' names.
use crate::compat::types::{Change, Clock, Command, Fallback, Feature, Out, Parsed, Reason, Repo, Res, Snapshot, Transport, WakeSpec};

/// `gh run list`: one REST call, plus `--follow`.
pub struct RunList;

/// The `run list` command, registered in `compat/registry.rs`.
pub static LIST: RunList = RunList;

impl Command for RunList {
    fn feature(&self, p: &Parsed) -> Feature {
        if p.json.is_some() { Feature::RunListJson } else { Feature::RunListText }
    }

    fn parse(&self, argv: &[String]) -> Res<Parsed> {
        let _ = argv;
        Err(Fallback(Reason::Todo("run list parse")))
    }

    fn fetch(&self, t: &dyn Transport, c: &dyn Clock, p: &Parsed, repo: &Repo) -> Res<Snapshot> {
        let _ = (t, c, p, repo);
        Err(Fallback(Reason::Todo("run list fetch")))
    }

    fn render(&self, s: &Snapshot, p: &Parsed, c: &dyn Clock) -> Res<Out> {
        let _ = (s, p, c);
        Err(Fallback(Reason::Todo("run list render")))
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

/// `gh run view <run-id>`: run and jobs in parallel, then annotations for failed jobs.
pub struct RunView;

/// The `run view` command, registered in `compat/registry.rs`.
pub static VIEW: RunView = RunView;

impl Command for RunView {
    fn feature(&self, p: &Parsed) -> Feature {
        if p.json.is_some() { Feature::RunViewJson } else { Feature::RunViewText }
    }

    fn parse(&self, argv: &[String]) -> Res<Parsed> {
        let _ = argv;
        Err(Fallback(Reason::Todo("run view parse")))
    }

    fn fetch(&self, t: &dyn Transport, c: &dyn Clock, p: &Parsed, repo: &Repo) -> Res<Snapshot> {
        let _ = (t, c, p, repo);
        Err(Fallback(Reason::Todo("run view fetch")))
    }

    fn render(&self, s: &Snapshot, p: &Parsed, c: &dyn Clock) -> Res<Out> {
        let _ = (s, p, c);
        Err(Fallback(Reason::Todo("run view render")))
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

/// `gh run watch <run-id>`: refreshes through `live::join`.
pub struct RunWatch;

/// The `run watch` command, registered in `compat/registry.rs`.
pub static WATCH: RunWatch = RunWatch;

impl Command for RunWatch {
    fn feature(&self, p: &Parsed) -> Feature {
        let _ = p;
        Feature::RunWatch
    }

    fn parse(&self, argv: &[String]) -> Res<Parsed> {
        let _ = argv;
        Err(Fallback(Reason::Todo("run watch parse")))
    }

    fn fetch(&self, t: &dyn Transport, c: &dyn Clock, p: &Parsed, repo: &Repo) -> Res<Snapshot> {
        let _ = (t, c, p, repo);
        Err(Fallback(Reason::Todo("run watch fetch")))
    }

    fn render(&self, s: &Snapshot, p: &Parsed, c: &dyn Clock) -> Res<Out> {
        let _ = (s, p, c);
        Err(Fallback(Reason::Todo("run watch render")))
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
