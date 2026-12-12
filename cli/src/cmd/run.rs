//! `pub static LIST`, `VIEW`, `WATCH`: `run list` (4.6), `run view` (4.7), `run watch` (4.8).
//!
//! Lane E. Ported from github.com/cli/cli (MIT, Copyright (c) 2019 GitHub Inc.) at v2.102.0:
//! `pkg/cmd/run/{list,view,watch}` and `pkg/cmd/run/shared` for the requests, the glyphs, the JOBS and
//! ANNOTATIONS blocks, the footers and the exit codes. Where the source and the spec summary disagree, the
//! source wins:
//! - `run list` takes `workflowName` from the workflow of each run (`GET actions/workflows`, then
//!   `GET actions/workflows/{id}` for ids not in the list; a 404 there is an empty name), not from the run's own
//!   `name`, so a renamed workflow prints its current name like gh. The two calls run in parallel.
//! - `run view` text fetches annotations for EVERY job (a successful job can carry warnings), the artifacts of the
//!   run and the PR of the run's branch (`owner/repo#N` in the header), not only annotations for failed jobs.
//!   Wave 1 is run + jobs + artifacts, wave 2 is the workflow, the PR and the annotations, all in parallel.
//! - `run view --json` never fetches what the requested fields do not need (jobs only for `jobs`, the workflow
//!   only for `workflowName`); `--exit-status` only matters in text mode (gh exports JSON and returns first).
//! - `run watch` in a pipe prints `Refreshing run status every N seconds. Press Ctrl+C to quit.`, a blank line
//!   and the run body per refresh, and the last body once. Like gh it shows steps for every job, caches the
//!   annotations of finished jobs (with gh's accumulation quirk, ported as is), and an already completed run is
//!   just `Run <workflow> (<id>) has already completed with '<conclusion>'`. We print a block only when it changes
//!   (spec 1.3, a documented deviation).
//!
//! A snapshot item is the gh-shaped JSON of the run with every whitelisted field; keys that start with `_` carry
//! what the text mode needs (`_title`, `_headRepo`, `_pr`, `_artifacts`, `_annotations`, `_denied`, `_already`).
//! `render::json::project` never copies them, so they cannot leak into `--json`.
use crate::compat::args::{self, FlagSpec};
use crate::compat::types::{Change, Clock, Command, Fallback, Feature, Key, Out, Parsed, Reason, Repo, Res, Row, Snapshot, Transport, WakeSpec};
use crate::render::json::{canonical, project, to_gh_string, validate_fields, RUN_LIST_FIELDS, RUN_VIEW_FIELDS};
use crate::render::table::run_list_row;
use crate::render::time::{elapsed, fuzzy_ago, parse_rfc3339};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

const ZERO_TIME: &str = "0001-01-01T00:00:00Z";
/// Go's zero `time.Time` in seconds since the epoch.
const ZERO_SECS: i64 = -62_135_596_800;
/// Default `-L` of `run list`.
const DEFAULT_LIMIT: usize = 20;
/// Default `-i` of `run watch`.
const DEFAULT_INTERVAL: u64 = 3;
/// More items than any real list holds: `rest_paged` stops at the end of the pages.
const ALL: usize = 100_000;

/// `gh run list --status` accepts exactly these (`shared.AllStatuses`).
const STATUSES: &[&str] = &[
    "queued", "completed", "in_progress", "requested", "waiting", "pending", "action_required", "cancelled", "failure",
    "neutral", "skipped", "stale", "startup_failure", "success", "timed_out",
];

const DENIED: &str = "requesting annotations returned 403 Forbidden as the token does not have sufficient permissions. Note that it is not currently possible to create a fine-grained PAT with the `checks:read` permission.";

fn flag(name: &str) -> Fallback { Fallback(Reason::Flag(name.to_string())) }

fn parse_err() -> Fallback { Fallback(Reason::Parse) }

// ---------------------------------------------------------------------------------------------------------------
// Small helpers

/// A string field: absent and null are Go's empty string; any other type is not what GitHub sends.
fn text_of(v: &Value, key: &str) -> Res<String> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(_) => Err(parse_err()),
    }
}

/// A non-negative integer field (absent and null are 0).
fn num_of(v: &Value, key: &str) -> Res<u64> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(0),
        Some(n) => n.as_u64().ok_or_else(parse_err),
    }
}

/// A REST time as Go prints it back: null is the zero time; a fraction or an offset would print differently
/// from what we keep, so only plain `...Z` seconds are accepted.
fn time_of(v: &Value, key: &str) -> Res<String> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(ZERO_TIME.to_string()),
        Some(Value::String(s)) if s.ends_with('Z') && !s.contains('.') && parse_rfc3339(s).is_some() => Ok(s.clone()),
        Some(_) => Err(parse_err()),
    }
}

fn secs(s: &str) -> i64 { parse_rfc3339(s).unwrap_or(ZERO_SECS) }

fn s<'a>(v: &'a Value, key: &str) -> &'a str { v.get(key).and_then(Value::as_str).unwrap_or("") }

type Task<'a> = Box<dyn FnOnce() -> Res<Value> + Send + 'a>;

/// At most this many requests are in flight at once (a matrix run has hundreds of jobs, each with an annotations
/// request; gh asks one at a time, and the API's secondary limits dislike hundreds at once).
const MAX_IN_FLIGHT: usize = 8;

/// Run the requests at the same time (a few scoped threads taking from one queue) and return their results in
/// the order of `tasks`. A panic in a task panics the caller after the other threads are done.
fn par<'a>(tasks: Vec<Task<'a>>) -> Vec<Res<Value>> {
    let n = tasks.len();
    let queue: Mutex<VecDeque<(usize, Task<'a>)>> = Mutex::new(tasks.into_iter().enumerate().collect());
    let results: Mutex<Vec<Option<Res<Value>>>> = Mutex::new((0..n).map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..n.min(MAX_IN_FLIGHT) {
            scope.spawn(|| loop {
                let next = queue.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
                let Some((i, task)) = next else { break };
                let r = task();
                results.lock().unwrap_or_else(|e| e.into_inner())[i] = Some(r);
            });
        }
    });
    results.into_inner().unwrap_or_else(|e| e.into_inner()).into_iter().map(|r| r.unwrap_or_else(|| Err(parse_err()))).collect()
}

/// What a poll remembers per URL: the ETag, the body it came with and whether a `Link: rel=next` followed it.
type Cached = (String, Value, bool);

/// ETags of the REST reads of this process, keyed by transport and path. A watch polls the same URLs for as long
/// as it lives; a 304 costs no rate-limit quota (spec 2.3 step 7), so each poll sends `If-None-Match`. A one-shot
/// command reads every URL once and never hits it. Bounded: a long watch has a handful of URLs.
static ETAGS: Mutex<BTreeMap<(usize, String), Cached>> = Mutex::new(BTreeMap::new());
const ETAG_ENTRIES: usize = 256;

/// `GET path`, with `If-None-Match` when this process has read the URL before. A 304 gives the remembered body.
/// The bool says whether the response had a next page.
fn get_cached(t: &dyn Transport, path: &str) -> Res<(Value, bool)> {
    let key = (t as *const dyn Transport as *const () as usize, path.to_string());
    let known = ETAGS.lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned();
    let r = t.rest(path, known.as_ref().map(|(etag, _, _)| etag.as_str()))?;
    if r.status == 304 {
        return known.map(|(_, body, next)| (body, next)).ok_or_else(parse_err);
    }
    let next = r.link_next.is_some();
    if let Some(etag) = r.etag.clone() {
        let mut cache = ETAGS.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= ETAG_ENTRIES { cache.clear(); }
        cache.insert(key, (etag, r.body.clone(), next));
    }
    Ok((r.body, next))
}

fn get<'a>(t: &'a dyn Transport, path: String) -> Task<'a> {
    Box::new(move || Ok(get_cached(t, &path)?.0))
}

/// The items of a REST list page: an array, or an object with one array field (`workflow_runs`, `workflows`).
fn page_items(body: Value) -> Res<Vec<Value>> {
    match body {
        Value::Array(a) => Ok(a),
        Value::Object(o) => {
            let mut arrays = o.into_iter().filter_map(|(_, v)| if let Value::Array(a) = v { Some(a) } else { None });
            match (arrays.next(), arrays.next()) {
                (Some(a), None) => Ok(a),
                _ => Err(parse_err()),
            }
        }
        _ => Err(parse_err()),
    }
}

/// A list of up to `max` items. The first page is read with an ETag; only when it is short and has a next page
/// does the transport walk the pages (uncached).
fn get_all<'a>(t: &'a dyn Transport, path: String, max: usize) -> Task<'a> {
    Box::new(move || {
        let (body, next) = get_cached(t, &path)?;
        let mut items = page_items(body)?;
        if items.len() >= max || !next {
            items.truncate(max);
            return Ok(Value::Array(items));
        }
        Ok(Value::Array(t.rest_paged(&path, max)?))
    })
}

/// Percent-encode a query value (everything but the unreserved characters).
fn pct(v: &str) -> String {
    let mut out = String::new();
    for b in v.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn run_id(p: &Parsed) -> Res<u64> {
    let id = p.id().ok_or_else(|| flag("<id>"))?;
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(flag("<id>"));
    }
    id.parse::<u64>().map_err(|_| flag("<id>"))
}

fn is_failure_state(conclusion: &str) -> bool { matches!(conclusion, "action_required" | "failure" | "startup_failure" | "timed_out") }

/// gh's `shared.Symbol` without color.
fn symbol(status: &str, conclusion: &str) -> &'static str {
    if status == "completed" {
        match conclusion {
            "success" => "✓",
            "skipped" | "neutral" => "-",
            _ => "X",
        }
    } else {
        "*"
    }
}

// ---------------------------------------------------------------------------------------------------------------
// REST objects to gh-shaped items

/// The gh-shaped item of a REST workflow run (`shared.Run.ExportData`) plus the `_` keys the text needs.
fn run_item(run: &Value, workflow_name: &str) -> Res<Value> {
    let id = run.get("id").and_then(Value::as_u64).ok_or_else(parse_err)?;
    let display_title = text_of(run, "display_title")?;
    let title = if display_title.is_empty() {
        let msg = run.get("head_commit").map(|c| text_of(c, "message")).transpose()?.unwrap_or_default();
        msg.split('\n').next().unwrap_or("").to_string()
    } else {
        display_title.clone()
    };
    let head_repo = run.get("head_repository").filter(|v| v.is_object());
    let owner = head_repo.and_then(|r| r.get("owner")).filter(|v| v.is_object()).map(|o| text_of(o, "login")).transpose()?.unwrap_or_default();
    let name = head_repo.map(|r| text_of(r, "name")).transpose()?.unwrap_or_default();
    let mut m = Map::new();
    m.insert("attempt".into(), json!(num_of(run, "run_attempt")?));
    m.insert("conclusion".into(), json!(text_of(run, "conclusion")?));
    m.insert("createdAt".into(), json!(time_of(run, "created_at")?));
    m.insert("databaseId".into(), json!(id));
    m.insert("displayTitle".into(), json!(display_title));
    m.insert("event".into(), json!(text_of(run, "event")?));
    m.insert("headBranch".into(), json!(text_of(run, "head_branch")?));
    m.insert("headSha".into(), json!(text_of(run, "head_sha")?));
    m.insert("name".into(), json!(text_of(run, "name")?));
    m.insert("number".into(), json!(num_of(run, "run_number")?));
    m.insert("startedAt".into(), json!(time_of(run, "run_started_at")?));
    m.insert("status".into(), json!(text_of(run, "status")?));
    m.insert("updatedAt".into(), json!(time_of(run, "updated_at")?));
    m.insert("url".into(), json!(text_of(run, "html_url")?));
    m.insert("workflowDatabaseId".into(), json!(num_of(run, "workflow_id")?));
    m.insert("workflowName".into(), json!(workflow_name));
    m.insert("_title".into(), json!(title));
    m.insert("_headRepo".into(), json!({"owner": owner, "name": name}));
    Ok(Value::Object(m))
}

/// The gh-shaped job of `run view --json jobs`.
fn job_item(j: &Value) -> Res<Value> {
    let steps = match j.get("steps") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|st| {
                Ok(json!({
                    "name": text_of(st, "name")?,
                    "status": text_of(st, "status")?,
                    "conclusion": text_of(st, "conclusion")?,
                    "number": num_of(st, "number")?,
                    "startedAt": time_of(st, "started_at")?,
                    "completedAt": time_of(st, "completed_at")?,
                }))
            })
            .collect::<Res<Vec<Value>>>()?,
        Some(_) => return Err(parse_err()),
    };
    Ok(json!({
        "databaseId": j.get("id").and_then(Value::as_u64).ok_or_else(parse_err)?,
        "status": text_of(j, "status")?,
        "conclusion": text_of(j, "conclusion")?,
        "name": text_of(j, "name")?,
        "steps": steps,
        "startedAt": time_of(j, "started_at")?,
        "completedAt": time_of(j, "completed_at")?,
        "url": text_of(j, "html_url")?,
    }))
}

fn annotation_item(job_name: &str, a: &Value) -> Res<Value> {
    Ok(json!({
        "job": job_name,
        "message": text_of(a, "message")?,
        "path": text_of(a, "path")?,
        "level": text_of(a, "annotation_level")?,
        "line": num_of(a, "start_line")?,
    }))
}

fn jobs_of(item: &Value) -> &[Value] { item.get("jobs").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) }

// ---------------------------------------------------------------------------------------------------------------
// Fetch pieces shared by view and watch

fn run_path(repo: &Repo, id: u64) -> String { format!("repos/{}/{}/actions/runs/{id}?exclude_pull_requests=true", repo.owner, repo.name) }

fn jobs_path(repo: &Repo, id: u64) -> String { format!("repos/{}/{}/actions/runs/{id}/jobs?per_page=100", repo.owner, repo.name) }

fn workflow_path(repo: &Repo, id: u64) -> String { format!("repos/{}/{}/actions/workflows/{id}", repo.owner, repo.name) }

fn annotations_path(repo: &Repo, job: u64) -> String { format!("repos/{}/{}/check-runs/{job}/annotations", repo.owner, repo.name) }

/// gh's `PullRequestForRun`: the newest PR of the run's branch whose head repo is the run's head repo, as
/// ` owner/repo#N` (with the leading space), or `""`. Any failure is "no PR", as in gh.
fn pr_for_run(t: &dyn Transport, repo: &Repo, run: &Value) -> String {
    let query = "query PullRequestForRun($owner: String!, $repo: String!, $headRefName: String!) {repository(owner: $owner, name: $repo) {pullRequests(headRefName: $headRefName, first: 1, orderBy: { field: CREATED_AT, direction: DESC }) {nodes {number,headRepository {owner {login},name}}}}}";
    let vars = json!({"owner": repo.owner, "repo": repo.name, "headRefName": s(run, "head_branch")});
    let Ok(data) = t.graphql(query, &vars) else { return String::new() };
    let want_owner = run.get("head_repository").and_then(|r| r.get("owner")).map(|o| s(o, "login")).unwrap_or("");
    let want_name = run.get("head_repository").map(|r| s(r, "name")).unwrap_or("");
    let nodes = data.get("repository").and_then(|r| r.get("pullRequests")).and_then(|p| p.get("nodes")).and_then(Value::as_array);
    let mut number = None;
    for pr in nodes.map(Vec::as_slice).unwrap_or(&[]) {
        let head = pr.get("headRepository").filter(|v| v.is_object());
        let owner = head.and_then(|h| h.get("owner")).map(|o| s(o, "login")).unwrap_or("");
        let name = head.map(|h| s(h, "name")).unwrap_or("");
        if owner == want_owner && name == want_name {
            number = pr.get("number").and_then(Value::as_u64);
        }
    }
    match number {
        Some(n) => format!(" {}#{n}", repo.full()),
        None => String::new(),
    }
}

/// The workflow's name from `GET actions/workflows/{id}`.
fn workflow_name_of(body: &Value) -> Res<String> { text_of(body, "name") }

/// Fetch one annotations list. A 404 is "none"; a 403 stays an error for the caller to turn into the notice.
fn annotations_task<'a>(t: &'a dyn Transport, repo: &Repo, job: u64) -> Task<'a> {
    let path = annotations_path(repo, job);
    Box::new(move || match get_cached(t, &path).map(|(body, _)| body) {
        Ok(body) => Ok(body),
        Err(Fallback(Reason::Http(404))) => Ok(Value::Array(Vec::new())),
        Err(e) => Err(e),
    })
}

/// Turn a job's annotations body into items. `Err(Http(403))` is `Ok(None)`: the notice replaces the section.
fn annotations_of(job_name: &str, result: Res<Value>) -> Res<Option<Vec<Value>>> {
    match result {
        Err(Fallback(Reason::Http(403))) => Ok(None),
        Err(e) => Err(e),
        Ok(Value::Array(a)) => a.iter().map(|x| annotation_item(job_name, x)).collect::<Res<Vec<_>>>().map(Some),
        Ok(Value::Null) => Ok(Some(Vec::new())),
        Ok(_) => Err(parse_err()),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Text blocks (shared.RenderRunHeader, RenderJobs, RenderAnnotations)

/// The started time of a run: `run_started_at`, or `created_at` when it never started (`Run.StartedTime`).
fn started_secs(item: &Value) -> i64 {
    let started = secs(s(item, "startedAt"));
    if started <= ZERO_SECS { secs(s(item, "createdAt")) } else { started }
}

fn render_header(item: &Value, now_secs: i64, pr: &str) -> String {
    format!(
        "{} {} {}{} · {}\nTriggered via {} {}",
        symbol(s(item, "status"), s(item, "conclusion")),
        s(item, "headBranch"),
        s(item, "workflowName"),
        pr,
        item.get("databaseId").and_then(Value::as_u64).unwrap_or(0),
        s(item, "event"),
        fuzzy_ago(now_secs, started_secs(item)),
    )
}

/// `RenderJobs`: one line per job, steps indented for a failed job or when `verbose`.
fn render_jobs(jobs: &[Value], verbose: bool) -> Res<String> {
    let mut lines: Vec<String> = Vec::new();
    for job in jobs {
        let (started, completed) = (secs(s(job, "startedAt")), secs(s(job, "completedAt")));
        // Go saturates a duration that spans the zero time; gh never sees that from GitHub, so do not guess it.
        if started <= ZERO_SECS && completed > ZERO_SECS {
            return Err(parse_err());
        }
        let took = if completed - started < 0 { String::new() } else { format!(" in {}", elapsed(completed - started)) };
        lines.push(format!(
            "{} {}{} (ID {})",
            symbol(s(job, "status"), s(job, "conclusion")),
            s(job, "name"),
            took,
            job.get("databaseId").and_then(Value::as_u64).unwrap_or(0)
        ));
        if verbose || is_failure_state(s(job, "conclusion")) {
            for st in job.get("steps").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
                lines.push(format!("  {} {}", symbol(s(st, "status"), s(st, "conclusion")), s(st, "name")));
            }
        }
    }
    Ok(lines.join("\n"))
}

/// `RenderAnnotations`: each annotation is two lines and the second ends with an extra newline.
fn render_annotations(items: &[Value]) -> String {
    let mut lines: Vec<String> = Vec::new();
    for a in items {
        let sym = match s(a, "level") {
            "failure" => "X",
            "warning" => "!",
            _ => "-",
        };
        lines.push(format!("{sym} {}", s(a, "message")));
        lines.push(format!("{}: {}#{}\n", s(a, "job"), s(a, "path"), a.get("line").and_then(Value::as_u64).unwrap_or(0)));
    }
    lines.join("\n")
}

fn annotation_items(item: &Value) -> &[Value] { item.get("_annotations").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) }

fn now_secs(c: &dyn Clock) -> i64 { c.now_ms().div_euclid(1000) }

// ---------------------------------------------------------------------------------------------------------------
// run list

/// `gh run list`: one REST call (and the workflow names in parallel), plus `--follow`.
pub struct RunList;

/// The `run list` command, registered in `compat/registry.rs`.
pub static LIST: RunList = RunList;

const LIST_FLAGS: &[FlagSpec] = &[
    args::REPO,
    args::JSON,
    args::LIMIT,
    FlagSpec { long: "branch", short: Some('b'), takes_value: true, repeatable: false },
    FlagSpec { long: "event", short: Some('e'), takes_value: true, repeatable: false },
    FlagSpec { long: "status", short: Some('s'), takes_value: true, repeatable: false },
    FlagSpec { long: "user", short: Some('u'), takes_value: true, repeatable: false },
    FlagSpec { long: "commit", short: Some('c'), takes_value: true, repeatable: false },
    FlagSpec { long: "follow", short: None, takes_value: false, repeatable: false },
    FlagSpec { long: "timeout", short: None, takes_value: true, repeatable: false },
    FlagSpec { long: "count", short: None, takes_value: true, repeatable: false },
];

/// Whether the names of the workflows are needed for this output.
fn needs_names(p: &Parsed) -> bool { p.json.as_ref().map_or(true, |f| f.iter().any(|x| x == "workflowName")) }

fn list_item_fields(p: &Parsed) -> Vec<String> {
    p.json.clone().unwrap_or_else(|| RUN_LIST_FIELDS.iter().map(|f| f.to_string()).collect())
}

/// The `run list` row of an item: gh prints `run.Title()`, which falls back to the head commit's first line.
fn list_row(item: &Value, now_ms: i64) -> Res<String> {
    let mut item = item.clone();
    let title = s(&item, "_title").to_string();
    if title.is_empty() {
        return Err(parse_err());
    }
    item["displayTitle"] = json!(title);
    // `Run.Duration` rounds a running run's age to the second, half up.
    run_list_row(&item, (now_ms + 500).div_euclid(1000)).ok_or_else(parse_err)
}

fn list_changes(prev: &Snapshot, next: &Snapshot, p: &Parsed) -> Vec<Change> {
    let fields = list_item_fields(p);
    let before: BTreeMap<&Key, &Value> = prev.items.iter().map(|(k, v)| (k, v)).collect();
    let mut changes = Vec::new();
    for (key, item) in &next.items {
        if before.get(key) == Some(&item) {
            continue;
        }
        // Rendering can only fail on a shape we never produce; a row that cannot render is skipped, not guessed.
        let Ok(text) = list_row(item, next.fetched_ms) else { continue };
        changes.push(Change::Upsert(key.clone(), Row { text, json: canonical(&project(item, &fields)) }));
    }
    let after: std::collections::BTreeSet<&Key> = next.items.iter().map(|(k, _)| k).collect();
    for (key, _) in &prev.items {
        if !after.contains(key) {
            changes.push(Change::Remove(key.clone()));
        }
    }
    changes
}

impl Command for RunList {
    fn feature(&self, p: &Parsed) -> Feature {
        if p.json.is_some() { Feature::RunListJson } else { Feature::RunListText }
    }

    fn parse(&self, argv: &[String]) -> Res<Parsed> {
        let p = Parsed::from_raw(args::parse(LIST_FLAGS, argv)?)?;
        if !p.raw.positionals.is_empty() {
            return Err(flag("<arg>")); // cobra.NoArgs
        }
        if p.limit == Some(0) {
            return Err(flag("limit")); // gh: "invalid limit"
        }
        if let Some(status) = p.raw.value("status") {
            if !STATUSES.contains(&status) {
                return Err(flag("status"));
            }
        }
        if p.follow.is_none() && (p.raw.value("timeout").is_some() || p.raw.value("count").is_some()) {
            return Err(flag("timeout"));
        }
        if let Some(fields) = &p.json {
            validate_fields(fields, RUN_LIST_FIELDS)?;
        }
        Ok(p)
    }

    fn fetch(&self, t: &dyn Transport, c: &dyn Clock, p: &Parsed, repo: &Repo) -> Res<Snapshot> {
        let limit = p.limit.unwrap_or(DEFAULT_LIMIT);
        let mut path = format!("repos/{}/{}/actions/runs?per_page={}&exclude_pull_requests=true", repo.owner, repo.name, limit.min(100));
        for (flag, param) in [("branch", "branch"), ("user", "actor"), ("status", "status"), ("event", "event"), ("commit", "head_sha")] {
            if let Some(v) = p.raw.value(flag).filter(|v| !v.is_empty()) {
                path.push_str(&format!("&{param}={}", pct(v)));
            }
        }
        let names = needs_names(p);
        let mut tasks = vec![get_all(t, path, limit)];
        if names {
            tasks.push(get_all(t, format!("repos/{}/{}/actions/workflows?per_page=100", repo.owner, repo.name), ALL));
        }
        let mut results = par(tasks).into_iter();
        let runs = match results.next() {
            Some(Ok(Value::Array(a))) => a,
            Some(Err(e)) => return Err(e),
            _ => return Err(parse_err()),
        };
        // gh only asks for the workflows when there are runs, and so does a failure of that call matter only then.
        let mut workflow_names: BTreeMap<u64, String> = BTreeMap::new();
        if names && !runs.is_empty() {
            match results.next() {
                Some(Ok(Value::Array(ws))) => {
                    for w in &ws {
                        workflow_names.insert(w.get("id").and_then(Value::as_u64).ok_or_else(parse_err)?, text_of(w, "name")?);
                    }
                }
                Some(Err(e)) => return Err(e),
                _ => return Err(parse_err()),
            }
            // Workflows that are not in the list (deleted, or run by an org ruleset): look each one up.
            let mut missing: Vec<u64> = Vec::new();
            for r in &runs {
                let wid = num_of(r, "workflow_id")?;
                if !workflow_names.contains_key(&wid) && !missing.contains(&wid) {
                    missing.push(wid);
                }
            }
            let lookups = par(missing.iter().map(|id| get(t, workflow_path(repo, *id))).collect());
            for (id, found) in missing.iter().zip(lookups) {
                match found {
                    Ok(body) => workflow_names.insert(*id, workflow_name_of(&body)?),
                    Err(Fallback(Reason::Http(404))) => workflow_names.insert(*id, String::new()),
                    Err(e) => return Err(e),
                };
            }
        }
        let mut items = Vec::with_capacity(runs.len());
        for r in &runs {
            let name = workflow_names.get(&num_of(r, "workflow_id")?).cloned().unwrap_or_default();
            let item = run_item(r, &name)?;
            let key = Key(item["databaseId"].to_string());
            items.push((key, item));
        }
        Ok(Snapshot { items, fetched_ms: c.now_ms() })
    }

    fn render(&self, snap: &Snapshot, p: &Parsed, c: &dyn Clock) -> Res<Out> {
        if let Some(fields) = &p.json {
            let all: Vec<Value> = snap.items.iter().map(|(_, v)| v.clone()).collect();
            let projected = project(&Value::Array(all), fields);
            return Ok(Out { stdout: to_gh_string(&projected), stderr: String::new(), code: 0 });
        }
        if snap.items.is_empty() {
            return Err(Fallback(Reason::Empty)); // gh: "no runs found"
        }
        let mut stdout = String::new();
        for (_, item) in &snap.items {
            stdout.push_str(&list_row(item, c.now_ms())?);
            stdout.push('\n');
        }
        Ok(Out { stdout, stderr: String::new(), code: 0 })
    }

    fn wake(&self, p: &Parsed, _repo: &Repo) -> Option<WakeSpec> {
        p.follow.as_ref()?;
        Some(WakeSpec { kinds: &["check", "touch"], predicate: wakes_run_list, safety_poll_secs: 10 })
    }

    fn diff(&self, prev: &Snapshot, next: &Snapshot, p: &Parsed) -> Vec<Change> { list_changes(prev, next, p) }

    /// A run that has not completed (queued, waiting, in progress) still changes without a webhook.
    fn is_pending(&self, snap: &Snapshot) -> bool { snap.items.iter().any(|(_, v)| s(v, "status") != "completed") }
}

/// `check` events of a workflow run, and `touch` events of a run. Branch and event filters are not applied: a
/// refetch is one REST call and the filter is the server's.
fn wakes_run_list(ev: &Value, _p: &Parsed) -> bool {
    match s(ev, "kind") {
        "check" => s(ev, "source") == "workflow_run",
        "touch" => s(ev, "item") == "run",
        _ => false,
    }
}

// ---------------------------------------------------------------------------------------------------------------
// run view

/// `gh run view <run-id>`: run, jobs and artifacts in parallel, then workflow, PR and annotations in parallel.
pub struct RunView;

/// The `run view` command, registered in `compat/registry.rs`.
pub static VIEW: RunView = RunView;

const VIEW_FLAGS: &[FlagSpec] = &[
    args::REPO,
    args::JSON,
    FlagSpec { long: "exit-status", short: None, takes_value: false, repeatable: false },
    FlagSpec { long: "verbose", short: Some('v'), takes_value: false, repeatable: false },
];

fn wants(p: &Parsed, field: &str) -> bool { p.json.as_ref().map_or(true, |f| f.iter().any(|x| x == field)) }

impl Command for RunView {
    fn feature(&self, p: &Parsed) -> Feature {
        if p.json.is_some() { Feature::RunViewJson } else { Feature::RunViewText }
    }

    fn parse(&self, argv: &[String]) -> Res<Parsed> {
        let p = Parsed::from_raw(args::parse(VIEW_FLAGS, argv)?)?;
        if p.raw.positionals.len() != 1 {
            return Err(flag("<id>")); // no id prompts (or fails) in gh; more than one is a usage error
        }
        if let Some(fields) = &p.json {
            validate_fields(fields, RUN_VIEW_FIELDS)?;
        }
        Ok(p)
    }

    fn fetch(&self, t: &dyn Transport, c: &dyn Clock, p: &Parsed, repo: &Repo) -> Res<Snapshot> {
        let id = run_id(p)?;
        let text = p.json.is_none();
        let (want_jobs, want_workflow) = (wants(p, "jobs"), wants(p, "workflowName"));
        // Wave 1.
        let mut tasks = vec![get(t, run_path(repo, id))];
        if want_jobs {
            tasks.push(get_all(t, jobs_path(repo, id), ALL));
        }
        if text {
            tasks.push(get_all(t, format!("repos/{}/{}/actions/runs/{id}/artifacts?per_page=100", repo.owner, repo.name), ALL));
        }
        let mut wave1 = par(tasks).into_iter();
        let run = wave1.next().ok_or_else(parse_err)??;
        let jobs = if want_jobs { Some(wave1.next().ok_or_else(parse_err)??) } else { None };
        let artifacts = if text { Some(wave1.next().ok_or_else(parse_err)??) } else { None };
        let job_items: Vec<Value> = match &jobs {
            Some(Value::Array(a)) => a.iter().map(job_item).collect::<Res<_>>()?,
            Some(_) => return Err(parse_err()),
            None => Vec::new(),
        };
        // Wave 2.
        let mut tasks: Vec<Task> = Vec::new();
        if want_workflow {
            tasks.push(get(t, workflow_path(repo, num_of(&run, "workflow_id")?)));
        }
        if text {
            let (t2, repo2, run2) = (t, repo.clone(), run.clone());
            tasks.push(Box::new(move || Ok(json!(pr_for_run(t2, &repo2, &run2)))));
            for j in &job_items {
                tasks.push(annotations_task(t, repo, j["databaseId"].as_u64().unwrap_or(0)));
            }
        }
        let mut wave2 = par(tasks).into_iter();
        let workflow = if want_workflow { workflow_name_of(&wave2.next().ok_or_else(parse_err)??)? } else { String::new() };
        let mut item = run_item(&run, &workflow)?;
        if want_jobs {
            item["jobs"] = Value::Array(job_items.clone());
        }
        if text {
            item["_pr"] = wave2.next().ok_or_else(parse_err)??;
            let mut found: Vec<Value> = Vec::new();
            let mut denied = false;
            for (j, result) in job_items.iter().zip(wave2) {
                match annotations_of(s(j, "name"), result)? {
                    Some(mut a) => found.append(&mut a),
                    None => {
                        denied = true;
                        break;
                    }
                }
            }
            item["_annotations"] = Value::Array(found);
            item["_denied"] = json!(denied);
            let list = match artifacts {
                Some(Value::Array(a)) => a,
                _ => return Err(parse_err()),
            };
            let names = list
                .iter()
                .map(|a| Ok(json!({"name": text_of(a, "name")?, "expired": a.get("expired").and_then(Value::as_bool).unwrap_or(false)})))
                .collect::<Res<Vec<Value>>>()?;
            item["_artifacts"] = Value::Array(names);
        }
        Ok(Snapshot { items: vec![(Key(id.to_string()), item)], fetched_ms: c.now_ms() })
    }

    fn render(&self, snap: &Snapshot, p: &Parsed, c: &dyn Clock) -> Res<Out> {
        let (_, item) = snap.items.first().ok_or_else(parse_err)?;
        if let Some(fields) = &p.json {
            // `Exporter.Write` returns before `--exit-status` is looked at: the code is 0.
            return Ok(Out { stdout: to_gh_string(&project(item, fields)), stderr: String::new(), code: 0 });
        }
        view_text(item, now_secs(c), p.raw.has("verbose"), p.exit_status)
    }

    fn wake(&self, _p: &Parsed, _repo: &Repo) -> Option<WakeSpec> { None }

    fn diff(&self, _prev: &Snapshot, _next: &Snapshot, _p: &Parsed) -> Vec<Change> { Vec::new() }

    fn is_pending(&self, _snap: &Snapshot) -> bool { false }
}

/// The text of `gh run view <id>` in a pipe.
fn view_text(item: &Value, now: i64, verbose: bool, exit_status: bool) -> Res<Out> {
    let conclusion = s(item, "conclusion");
    let jobs = jobs_of(item);
    let url = s(item, "url");
    let mut out = String::new();
    out.push('\n');
    out.push_str(&render_header(item, now, s(item, "_pr")));
    out.push_str("\n\n");
    let failed = is_failure_state(conclusion);
    // `len(jobs) == 0 && conclusion == failure || conclusion == startup_failure`
    if (jobs.is_empty() && conclusion == "failure") || conclusion == "startup_failure" {
        out.push_str("X This run likely failed because of a workflow file issue.\n\n");
        out.push_str(&format!("For more information, see: {url}\n"));
        return Ok(Out { stdout: out, stderr: String::new(), code: i32::from(exit_status) });
    }
    out.push_str("JOBS\n");
    out.push_str(&render_jobs(jobs, verbose)?);
    out.push('\n');
    if item.get("_denied").and_then(Value::as_bool).unwrap_or(false) {
        out.push_str(&format!("\nANNOTATIONS\n{DENIED}\n"));
    } else if !annotation_items(item).is_empty() {
        out.push_str(&format!("\nANNOTATIONS\n{}\n", render_annotations(annotation_items(item))));
    }
    let artifacts = item.get("_artifacts").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    if !artifacts.is_empty() {
        out.push_str("\nARTIFACTS\n");
        for a in artifacts {
            let badge = if a.get("expired").and_then(Value::as_bool).unwrap_or(false) { " (expired)" } else { "" };
            out.push_str(&format!("{}{badge}\n", s(a, "name")));
        }
    }
    out.push('\n');
    let id = item.get("databaseId").and_then(Value::as_u64).unwrap_or(0);
    if failed {
        out.push_str(&format!("To see what failed, try: gh run view {id} --log-failed\n"));
    } else if jobs.len() == 1 {
        out.push_str(&format!("For more information about the job, try: gh run view --job={}\n", jobs[0]["databaseId"].as_u64().unwrap_or(0)));
    } else {
        out.push_str("For more information about a job, try: gh run view --job=<job-id>\n");
    }
    out.push_str(&format!("View this run on GitHub: {url}\n"));
    Ok(Out { stdout: out, stderr: String::new(), code: i32::from(exit_status && failed) })
}

// ---------------------------------------------------------------------------------------------------------------
// run watch

/// What `run watch` remembers between refreshes (gh keeps the same in local variables of `watchRun`).
#[derive(Default)]
struct WatchState {
    /// The first fetch decides: `Some(true)` the run was already completed at the start.
    started_completed: Option<bool>,
    /// The PR of the run's branch, looked up once (` owner/repo#N` or empty).
    pr: Option<String>,
    /// gh's `annotationCache`: job id to the annotations accumulated when it was stored.
    annotations: BTreeMap<u64, Vec<Value>>,
}

/// `gh run watch <run-id>`: refreshes through `live::join`.
pub struct RunWatch {
    state: Mutex<WatchState>,
}

impl Default for RunWatch {
    fn default() -> Self { RunWatch::new() }
}

impl RunWatch {
    pub const fn new() -> Self { RunWatch { state: Mutex::new(WatchState { started_completed: None, pr: None, annotations: BTreeMap::new() }) } }
}

/// The `run watch` command, registered in `compat/registry.rs`.
pub static WATCH: RunWatch = RunWatch::new();

const WATCH_FLAGS: &[FlagSpec] = &[
    args::REPO,
    FlagSpec { long: "interval", short: Some('i'), takes_value: true, repeatable: false },
    FlagSpec { long: "exit-status", short: None, takes_value: false, repeatable: false },
];

impl Command for RunWatch {
    fn feature(&self, _p: &Parsed) -> Feature { Feature::RunWatch }

    fn parse(&self, argv: &[String]) -> Res<Parsed> {
        let p = Parsed::from_raw(args::parse(WATCH_FLAGS, argv)?)?;
        if p.raw.positionals.len() != 1 {
            return Err(flag("<id>"));
        }
        if p.interval_secs == Some(0) {
            return Err(flag("interval"));
        }
        Ok(p)
    }

    fn fetch(&self, t: &dyn Transport, c: &dyn Clock, p: &Parsed, repo: &Repo) -> Res<Snapshot> {
        let id = run_id(p)?;
        let seen = self.state.lock().unwrap_or_else(|e| e.into_inner()).started_completed.is_some();
        let (run, jobs_body) = if seen {
            let mut wave1 = par(vec![get(t, run_path(repo, id)), get_all(t, jobs_path(repo, id), ALL)]).into_iter();
            (wave1.next().ok_or_else(parse_err)??, wave1.next().ok_or_else(parse_err)?)
        } else {
            // The first look: a run that is already done needs nothing but the run and its workflow, and two
            // parallel requests would open a second connection (a second TLS handshake) for a jobs list nobody
            // prints. So the run goes alone, and the jobs follow only when it is still going.
            let run = get(t, run_path(repo, id))()?;
            let jobs = if s(&run, "status") == "completed" { Ok(Value::Null) } else { get_all(t, jobs_path(repo, id), ALL)() };
            (run, jobs)
        };
        let completed = s(&run, "status") == "completed";
        let (first_completed, known_pr, cached): (bool, Option<String>, Vec<u64>) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let first = *st.started_completed.get_or_insert(completed);
            (first, st.pr.clone(), st.annotations.keys().copied().collect())
        };
        let wid = num_of(&run, "workflow_id")?;
        // An already completed run is one line: gh looks at nothing but the run and its workflow.
        if first_completed {
            let workflow = workflow_name_of(&get(t, workflow_path(repo, wid))()?)?;
            let mut item = run_item(&run, &workflow)?;
            item["_already"] = json!(true);
            return Ok(Snapshot { items: vec![(Key(id.to_string()), item)], fetched_ms: c.now_ms() });
        }
        let job_items: Vec<Value> = match jobs_body? {
            Value::Array(a) => a.iter().map(job_item).collect::<Res<_>>()?,
            _ => return Err(parse_err()),
        };
        // Wave 2: the workflow name, the PR (once) and the annotations of jobs that are not cached.
        let uncached: Vec<&Value> = job_items.iter().filter(|j| !cached.contains(&j["databaseId"].as_u64().unwrap_or(0))).collect();
        let mut tasks: Vec<Task> = vec![get(t, workflow_path(repo, wid))];
        if known_pr.is_none() {
            let (t2, repo2, run2) = (t, repo.clone(), run.clone());
            tasks.push(Box::new(move || Ok(json!(pr_for_run(t2, &repo2, &run2)))));
        }
        for j in &uncached {
            tasks.push(annotations_task(t, repo, j["databaseId"].as_u64().unwrap_or(0)));
        }
        let mut wave2 = par(tasks).into_iter();
        let workflow = workflow_name_of(&wave2.next().ok_or_else(parse_err)??)?;
        let pr = match known_pr {
            Some(pr) => pr,
            None => wave2.next().ok_or_else(parse_err)??.as_str().unwrap_or("").to_string(),
        };
        let mut fetched: BTreeMap<u64, Res<Value>> = BTreeMap::new();
        for (j, r) in uncached.iter().zip(wave2) {
            fetched.insert(j["databaseId"].as_u64().unwrap_or(0), r);
        }
        // gh's loop, quirks included: a cached job REPLACES the running list (`annotations = as`), a fetched one
        // appends to it, and what is cached for a finished job is the list accumulated so far.
        let mut annotations: Vec<Value> = Vec::new();
        let mut denied = false;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.pr = Some(pr.clone());
        for j in &job_items {
            let jid = j["databaseId"].as_u64().unwrap_or(0);
            if let Some(cached) = st.annotations.get(&jid) {
                annotations = cached.clone();
                continue;
            }
            let result = fetched.remove(&jid).ok_or_else(parse_err)?;
            match annotations_of(s(j, "name"), result)? {
                None => {
                    denied = true;
                    break;
                }
                Some(mut more) => {
                    annotations.append(&mut more);
                    if s(j, "status") != "in_progress" {
                        st.annotations.insert(jid, annotations.clone());
                    }
                }
            }
        }
        drop(st);
        let mut item = run_item(&run, &workflow)?;
        item["jobs"] = Value::Array(job_items);
        item["_pr"] = json!(pr);
        item["_annotations"] = Value::Array(annotations);
        item["_denied"] = json!(denied);
        Ok(Snapshot { items: vec![(Key(id.to_string()), item)], fetched_ms: c.now_ms() })
    }

    fn render(&self, snap: &Snapshot, p: &Parsed, c: &dyn Clock) -> Res<Out> {
        let (_, item) = snap.items.first().ok_or_else(parse_err)?;
        let conclusion = s(item, "conclusion");
        let code = i32::from(p.exit_status && conclusion != "success");
        let id = item.get("databaseId").and_then(Value::as_u64).unwrap_or(0);
        if item.get("_already").and_then(Value::as_bool).unwrap_or(false) {
            let stdout = format!("Run {} ({id}) has already completed with '{conclusion}'\n", s(item, "workflowName"));
            return Ok(Out { stdout, stderr: String::new(), code });
        }
        let jobs = jobs_of(item);
        let mut body = String::new();
        body.push_str(&render_header(item, now_secs(c), s(item, "_pr")));
        body.push_str("\n\n");
        if !jobs.is_empty() {
            body.push_str("JOBS\n");
            body.push_str(&render_jobs(jobs, true)?);
            body.push('\n');
            if item.get("_denied").and_then(Value::as_bool).unwrap_or(false) {
                // gh prints this one with Fprintf and no newline.
                body.push_str(&format!("\nANNOTATIONS\n{DENIED}"));
            } else if !annotation_items(item).is_empty() {
                body.push_str(&format!("\nANNOTATIONS\n{}\n", render_annotations(annotation_items(item))));
            }
        }
        let mut stdout = String::new();
        if s(item, "status") != "completed" {
            let secs = p.interval_secs.unwrap_or(DEFAULT_INTERVAL);
            stdout.push_str(&format!("Refreshing run status every {secs} seconds. Press Ctrl+C to quit.\n\n"));
        }
        stdout.push_str(&body);
        Ok(Out { stdout, stderr: String::new(), code })
    }

    fn wake(&self, _p: &Parsed, _repo: &Repo) -> Option<WakeSpec> {
        Some(WakeSpec { kinds: &["check", "touch"], predicate: wakes_run, safety_poll_secs: DEFAULT_INTERVAL })
    }

    /// `run watch` reprints whole blocks (`Kind::Watch`): there is nothing to diff.
    fn diff(&self, _prev: &Snapshot, _next: &Snapshot, _p: &Parsed) -> Vec<Change> { Vec::new() }

    fn is_pending(&self, snap: &Snapshot) -> bool { snap.items.iter().any(|(_, v)| s(v, "status") != "completed") }
}

/// The run id a URL points at: the digits after `/actions/runs/`.
fn run_id_in_url(url: &str) -> Option<u64> {
    let rest = url.split("/actions/runs/").nth(1)?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// `check` events of a `workflow_run` whose url is this run's, and `touch` events of this run.
fn wakes_run(ev: &Value, p: &Parsed) -> bool {
    let Ok(id) = run_id(p) else { return false };
    match s(ev, "kind") {
        "check" => s(ev, "source") == "workflow_run" && run_id_in_url(s(ev, "url")) == Some(id),
        "touch" => {
            s(ev, "item") == "run"
                && match ev.get("id") {
                    Some(Value::Number(n)) => n.as_u64() == Some(id),
                    Some(Value::String(x)) => x.parse::<u64>().ok() == Some(id),
                    _ => false,
                }
        }
        _ => false,
    }
}

#[cfg(test)]
pub(crate) mod tests;
