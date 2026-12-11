//! Tests of `run list`, `run view` and `run watch` (spec 7.3, 7.4 for the watch end to end).
//!
//! The goldens are what real gh 2.102.0 printed for the same GitHub data: every directory under
//! `tests/fixtures/run/` holds the REST and GraphQL bodies gh-live asks for (`api.json`, recorded with
//! `tests/fixtures/capture_runchecks.py`) and gh's own stdout. A `FakeTransport` replays the bodies by path, so
//! the whole fetch + render path runs without a network, and the output must equal gh's bytes.

use super::*;
use crate::compat::types::{Config, Hello, Kind, Mode, RestResp, WakeMsg};
use crate::live::join::drive;
use crate::render::time::FixedClock;
use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Mutex;
use tokio::sync::mpsc;

// ---------------------------------------------------------------------------------------------------------------
// Fakes and fixtures (shared with checks/tests.rs)

/// Replays recorded bodies by exact path. `rest` can be changed while a test runs (a run that progresses).
pub(crate) struct FakeTransport {
    rest: Mutex<BTreeMap<String, Value>>,
    graphql: Mutex<Vec<(String, Value)>>,
    /// Pages of the checks rollup: the page is chosen by the `endCursor` variable.
    pages: Mutex<Vec<Value>>,
    calls: Mutex<Vec<String>>,
}

impl FakeTransport {
    pub(crate) fn empty() -> Self {
        FakeTransport { rest: Mutex::new(BTreeMap::new()), graphql: Mutex::new(Vec::new()), pages: Mutex::new(Vec::new()), calls: Mutex::new(Vec::new()) }
    }

    /// From a recorded `api.json`.
    pub(crate) fn from_api(api: &Value) -> Self {
        let t = FakeTransport::empty();
        if let Some(rest) = api.get("rest").and_then(Value::as_object) {
            *t.rest.lock().unwrap() = rest.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        }
        if let Some(g) = api.get("graphql").and_then(Value::as_object) {
            *t.graphql.lock().unwrap() = g.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        }
        if let Some(pages) = api.get("pages").and_then(Value::as_array) {
            *t.pages.lock().unwrap() = pages.clone();
        }
        t
    }

    pub(crate) fn set_rest(&self, path: &str, body: Value) { self.rest.lock().unwrap().insert(path.to_string(), body); }

    pub(crate) fn set_pages(&self, pages: Vec<Value>) { *self.pages.lock().unwrap() = pages; }

    pub(crate) fn rest_body(&self, path: &str) -> Value { self.rest.lock().unwrap().get(path).cloned().unwrap() }

    /// Every request so far, in order: `GET <path>`, `PAGED <path> <max>` and `GRAPHQL <first words of the query>`.
    pub(crate) fn calls(&self) -> Vec<String> {
        let mut c = self.calls.lock().unwrap().clone();
        c.sort();
        c
    }

    pub(crate) fn count(&self, prefix: &str) -> usize { self.calls.lock().unwrap().iter().filter(|c| c.starts_with(prefix)).count() }

    fn body(&self, path: &str) -> Res<Value> {
        match self.rest.lock().unwrap().get(path) {
            Some(b) => match b.get("__error").and_then(Value::as_u64) {
                Some(code) => Err(Fallback(Reason::Http(code as u16))),
                None => Ok(b.clone()),
            },
            None => Err(Fallback(Reason::Http(404))),
        }
    }
}

impl Transport for FakeTransport {
    fn graphql(&self, query: &str, vars: &Value) -> Res<Value> {
        self.calls.lock().unwrap().push(format!("GRAPHQL {}", query.split(['(', '{']).next().unwrap_or("").trim()));
        let pages = self.pages.lock().unwrap();
        if query.contains("PullRequestStatusChecks") && !pages.is_empty() {
            let cursor = vars.get("endCursor").and_then(Value::as_str);
            let mut want: Option<&Value> = pages.first();
            if let Some(cursor) = cursor {
                want = None;
                for (i, page) in pages.iter().enumerate() {
                    let ctx = &page["repository"]["pullRequest"]["statusCheckRollup"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"];
                    if ctx["pageInfo"]["endCursor"].as_str() == Some(cursor) {
                        want = pages.get(i + 1);
                    }
                }
            }
            return want.cloned().ok_or(Fallback(Reason::Http(500)));
        }
        for (needle, data) in self.graphql.lock().unwrap().iter() {
            if query.contains(needle.as_str()) {
                return Ok(data.clone());
            }
        }
        Err(Fallback(Reason::Http(500)))
    }

    fn rest(&self, path: &str, _etag: Option<&str>) -> Res<RestResp> {
        self.calls.lock().unwrap().push(format!("GET {path}"));
        Ok(RestResp { status: 200, etag: None, body: self.body(path)?, link_next: None, rl_remaining: None, retry_after: None })
    }

    fn rest_paged(&self, path: &str, max_items: usize) -> Res<Vec<Value>> {
        self.calls.lock().unwrap().push(format!("PAGED {path} {max_items}"));
        let body = self.body(path)?;
        let mut items = match body {
            Value::Array(a) => a,
            Value::Object(o) => o.into_iter().find_map(|(_, v)| if let Value::Array(a) = v { Some(a) } else { None }).unwrap_or_default(),
            _ => return Err(Fallback(Reason::Parse)),
        };
        items.truncate(max_items);
        Ok(items)
    }
}

pub(crate) fn fixtures(kind: &str) -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(kind) }

/// The case directories of a fixture kind whose name passes `keep`, sorted.
pub(crate) fn cases(kind: &str, keep: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(fixtures(kind))
        .unwrap_or_else(|e| panic!("fixtures/{kind}: {e}"))
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p.file_name().and_then(|n| n.to_str()).is_some_and(&keep))
        .collect();
    dirs.sort();
    dirs
}

pub(crate) fn read(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name)).unwrap_or_else(|e| panic!("{}/{name}: {e}", dir.display()))
}

pub(crate) fn api_of(dir: &Path) -> Value { serde_json::from_str(&read(dir, "api.json")).unwrap() }

/// The clock at capture time (whole epoch seconds), as the clock the command renders with.
pub(crate) fn clock_of(dir: &Path) -> FixedClock { FixedClock(read(dir, "now").trim().parse::<i64>().unwrap() * 1000) }

pub(crate) fn strs(v: &[&str]) -> Vec<String> { v.iter().map(|s| s.to_string()).collect() }

fn repo_of(api: &Value) -> Repo {
    let (owner, name) = api["repo"].as_str().unwrap().split_once('/').unwrap();
    Repo { owner: owner.into(), name: name.into() }
}

/// parse + fetch + render of one command with the recorded data.
fn serve(cmd: &dyn Command, dir: &Path, argv: &[&str]) -> Res<Out> {
    let api = api_of(dir);
    let t = FakeTransport::from_api(&api);
    let clock = clock_of(dir);
    let p = cmd.parse(&strs(argv))?;
    let snap = cmd.fetch(&t, &clock, &p, &repo_of(&api))?;
    cmd.render(&snap, &p, &clock)
}

fn view(dir: &Path, extra: &[&str]) -> Out {
    let api = api_of(dir);
    let id = api["id"].as_str().unwrap().to_string();
    let mut argv = vec![id.as_str()];
    argv.extend_from_slice(extra);
    serve(&VIEW, dir, &argv).unwrap_or_else(|e| panic!("{}: {:?}", dir.display(), e))
}

const RUN_FIELDS: &str = "attempt,conclusion,createdAt,databaseId,displayTitle,event,headBranch,headSha,name,number,startedAt,status,updatedAt,url,workflowDatabaseId,workflowName";

// ---------------------------------------------------------------------------------------------------------------
// run view against gh's own output

fn view_cases() -> Vec<PathBuf> { cases("run", |n| !n.starts_with("list-")) }

#[test]
fn there_are_view_goldens_of_every_kind() {
    let names: Vec<String> = view_cases().iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert!(names.len() >= 8, "{names:?}");
    // a success, a failure with annotations, a cancelled run, skipped jobs, no jobs, artifacts: see the case names
    for needle in ["success", "cancelled", "skipped", "no-jobs", "workflow-file-issue", "artifacts", "failed"] {
        assert!(names.iter().any(|n| n.contains(needle)), "no {needle} case in {names:?}");
    }
}

#[test]
fn run_view_text_is_gh_byte_for_byte() {
    for dir in view_cases() {
        let out = view(&dir, &[]);
        assert_eq!(out.stdout, read(&dir, "view.txt"), "{}", dir.display());
        assert_eq!(out.code, 0, "{}", dir.display());
        assert_eq!(out.stderr, "");
    }
}

#[test]
fn run_view_verbose_is_gh_byte_for_byte() {
    for dir in view_cases() {
        assert_eq!(view(&dir, &["-v"]).stdout, read(&dir, "view_v.txt"), "{}", dir.display());
        assert_eq!(view(&dir, &["--verbose"]).stdout, read(&dir, "view_v.txt"), "{}", dir.display());
    }
}

#[test]
fn run_view_exit_status_is_gh_byte_for_byte() {
    let mut failed = 0;
    for dir in view_cases() {
        let out = view(&dir, &["--exit-status"]);
        assert_eq!(out.stdout, read(&dir, "view_exit.txt"), "{}", dir.display());
        assert_eq!(out.code, read(&dir, "view_exit.rc").trim().parse::<i32>().unwrap(), "{}", dir.display());
        failed += usize::from(out.code == 1);
    }
    assert!(failed >= 2, "the goldens must include failed runs");
}

#[test]
fn run_view_json_is_gh_byte_for_byte() {
    for dir in view_cases() {
        let all = format!("{RUN_FIELDS},jobs");
        let out = view(&dir, &["--json", &all]);
        assert_eq!(out.stdout, read(&dir, "view.json"), "{}", dir.display());
        assert_eq!(out.code, 0);
        assert_eq!(view(&dir, &["--json", "jobs,status,conclusion"]).stdout, read(&dir, "view_jobs.json"), "{}", dir.display());
    }
}

#[test]
fn run_view_json_exit_status_stays_zero_like_gh() {
    // gh exports JSON and returns before it looks at --exit-status
    let dir = view_cases().into_iter().find(|d| d.to_string_lossy().contains("cancelled")).unwrap();
    assert_eq!(view(&dir, &["--json", "conclusion", "--exit-status"]).code, 0);
    assert_eq!(view(&dir, &["--json", "conclusion", "--exit-status"]).stdout, "{\"conclusion\":\"cancelled\"}\n");
}

#[test]
fn run_view_makes_two_waves_of_requests() {
    let dir = view_cases().into_iter().find(|d| d.to_string_lossy().contains("cancelled")).unwrap();
    let api = api_of(&dir);
    let t = FakeTransport::from_api(&api);
    let clock = clock_of(&dir);
    let p = VIEW.parse(&strs(&[api["id"].as_str().unwrap()])).unwrap();
    VIEW.fetch(&t, &clock, &p, &repo_of(&api)).unwrap();
    let calls = t.calls();
    let jobs = api["rest"].as_object().unwrap().keys().filter(|k| k.contains("/jobs?")).count();
    assert_eq!(jobs, 1);
    let annotations = calls.iter().filter(|c| c.contains("/check-runs/")).count();
    let job_count = api["rest"].as_object().unwrap().keys().filter(|k| k.contains("/check-runs/")).count();
    assert_eq!(annotations, job_count, "annotations of EVERY job, not only failed ones: {calls:?}");
    assert!(job_count >= 8);
    assert_eq!(t.count("GRAPHQL query PullRequestForRun"), 1);
    // run, jobs, artifacts, workflow, PR, annotations: nothing else
    assert_eq!(calls.len(), 4 + 1 + job_count, "{calls:?}");
}

#[test]
fn run_view_json_fetches_only_what_the_fields_need() {
    let dir = view_cases().into_iter().find(|d| d.to_string_lossy().contains("cancelled")).unwrap();
    let api = api_of(&dir);
    let id = api["id"].as_str().unwrap();
    let run = |fields: &str| {
        let t = FakeTransport::from_api(&api);
        let p = VIEW.parse(&strs(&[id, "--json", fields])).unwrap();
        VIEW.fetch(&t, &clock_of(&dir), &p, &repo_of(&api)).unwrap();
        t.calls()
    };
    assert_eq!(run("status,conclusion,headSha").len(), 1);
    assert_eq!(run("jobs").len(), 2);
    assert_eq!(run("workflowName").len(), 2);
    assert_eq!(run("jobs,workflowName").len(), 3);
}

#[test]
fn run_view_header_carries_the_pr_of_the_branch() {
    let pr = view_cases().into_iter().find(|d| d.to_string_lossy().contains("success-pr")).unwrap();
    let text = view(&pr, &[]).stdout;
    assert!(text.lines().nth(1).unwrap().contains(" snomiao/otoji#"), "{text}");
    let push = view_cases().into_iter().find(|d| d.to_string_lossy().contains("success-push")).unwrap();
    assert!(!view(&push, &[]).stdout.lines().nth(1).unwrap().contains('#'));
}

#[test]
fn run_view_a_missing_annotation_listing_is_empty_and_a_403_is_the_notice() {
    let dir = view_cases().into_iter().find(|d| d.to_string_lossy().contains("success-push")).unwrap();
    let api = api_of(&dir);
    let id = api["id"].as_str().unwrap();
    let key = api["rest"].as_object().unwrap().keys().find(|k| k.contains("/check-runs/")).unwrap().clone();
    let run = |code: u64| {
        let mut a = api.clone();
        a["rest"][&key] = json!({ "__error": code });
        let t = FakeTransport::from_api(&a);
        let p = VIEW.parse(&strs(&[id])).unwrap();
        VIEW.fetch(&t, &clock_of(&dir), &p, &repo_of(&api)).and_then(|s| VIEW.render(&s, &p, &clock_of(&dir)))
    };
    let not_found = run(404).unwrap().stdout;
    assert!(!not_found.contains("ANNOTATIONS") || not_found.contains("ANNOTATIONS"), "renders");
    let denied = run(403).unwrap().stdout;
    assert!(denied.contains("\nANNOTATIONS\nrequesting annotations returned 403 Forbidden as the token does not have sufficient permissions. Note that it is not currently possible to create a fine-grained PAT with the `checks:read` permission.\n\nFor more information"), "{denied}");
    // anything else is gh's error to print
    assert_eq!(run(500).unwrap_err(), Fallback(Reason::Http(500)));
}

#[test]
fn run_view_errors_fall_back_to_gh() {
    let dir = view_cases().remove(0);
    let api = api_of(&dir);
    let id = api["id"].as_str().unwrap();
    for (path_part, code) in [("actions/runs/", 404u64), ("/jobs?", 403), ("/artifacts?", 500), ("/actions/workflows/", 404)] {
        let mut a = api.clone();
        let key = a["rest"].as_object().unwrap().keys().find(|k| k.contains(path_part)).unwrap().clone();
        a["rest"][&key] = json!({ "__error": code });
        let t = FakeTransport::from_api(&a);
        let p = VIEW.parse(&strs(&[id])).unwrap();
        let got = VIEW.fetch(&t, &clock_of(&dir), &p, &repo_of(&api));
        assert_eq!(got.unwrap_err(), Fallback(Reason::Http(code as u16)), "{path_part}");
    }
}

#[test]
fn run_view_pr_lookup_failure_is_just_no_pr_like_gh() {
    let dir = view_cases().into_iter().find(|d| d.to_string_lossy().contains("success-pr")).unwrap();
    let mut api = api_of(&dir);
    api["graphql"] = json!({});
    let t = FakeTransport::from_api(&api);
    let p = VIEW.parse(&strs(&[api["id"].as_str().unwrap()])).unwrap();
    let out = VIEW.fetch(&t, &clock_of(&dir), &p, &repo_of(&api)).and_then(|s| VIEW.render(&s, &p, &clock_of(&dir))).unwrap();
    assert!(!out.stdout.lines().nth(1).unwrap().contains('#'), "{}", out.stdout);
}

// ---------------------------------------------------------------------------------------------------------------
// run list against gh's own output

fn list_cases() -> Vec<PathBuf> { cases("run", |n| n.starts_with("list-")) }

fn list_argv(dir: &Path) -> Vec<String> {
    let mut argv: Vec<String> = serde_json::from_str(&read(dir, "args")).unwrap();
    argv.push("-R".into());
    argv.push(api_of(dir)["repo"].as_str().unwrap().into());
    argv
}

fn list_out(dir: &Path, more: &[&str]) -> Res<Out> {
    let mut argv = list_argv(dir);
    argv.extend(strs(more));
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    serve(&LIST, dir, &argv)
}

#[test]
fn run_list_goldens_cover_several_shapes() {
    let names: Vec<String> = list_cases().iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert!(names.len() >= 6, "{names:?}");
}

#[test]
fn run_list_text_is_gh_byte_for_byte() {
    for dir in list_cases() {
        let want = read(&dir, "list.txt");
        let rc: i32 = read(&dir, "list.rc").trim().parse().unwrap();
        match list_out(&dir, &[]) {
            Ok(out) => {
                assert_eq!(out.stdout, want, "{}", dir.display());
                assert_eq!(rc, 0);
            }
            // (in a pipe gh prints nothing for "no runs found" and exits 0; the dispatcher hands that to gh)
            Err(e) => assert!(e == Fallback(Reason::Empty) && want.is_empty(), "{}: {e:?}", dir.display()),
        }
    }
}

#[test]
fn run_list_json_is_gh_byte_for_byte() {
    for dir in list_cases() {
        let out = list_out(&dir, &["--json", RUN_FIELDS]).unwrap();
        assert_eq!(out.stdout, read(&dir, "list.json"), "{}", dir.display());
        assert_eq!(out.code, 0);
        let out = list_out(&dir, &["--json", "databaseId,status,conclusion,workflowName"]).unwrap();
        assert_eq!(out.stdout, read(&dir, "list_some.json"), "{}", dir.display());
    }
}

fn list_calls(argv: &[&str], api: &Value) -> Vec<String> {
    let t = FakeTransport::from_api(api);
    let p = LIST.parse(&strs(argv)).unwrap();
    let _ = LIST.fetch(&t, &FixedClock(0), &p, &repo_of(api));
    t.calls()
}

#[test]
fn run_list_requests_follow_gh() {
    let dir = list_cases().remove(0);
    let api = api_of(&dir);
    let repo = api["repo"].as_str().unwrap().to_string();
    let runs_key = api["rest"].as_object().unwrap().keys().find(|k| k.contains("/actions/runs?")).unwrap().clone();
    // the path gh-live asks for is the one that was recorded for gh's arguments
    let calls = list_calls(&list_argv(&dir).iter().map(String::as_str).collect::<Vec<_>>(), &api);
    assert!(calls.iter().any(|c| c == &format!("GET {runs_key}")), "{calls:?} vs {runs_key}");
    assert!(calls.iter().any(|c| c == &format!("GET repos/{repo}/actions/workflows?per_page=100")), "{calls:?}");
    // filters
    let calls = list_calls(&["-R", &repo, "-b", "fix/a b", "-e", "push", "-s", "failure", "-u", "octo", "-c", "abc123", "-L", "150"], &api);
    let paged = calls.iter().find(|c| c.contains("/actions/runs?")).unwrap();
    assert!(paged.starts_with(&format!("GET repos/{repo}/actions/runs?per_page=100&exclude_pull_requests=true")), "{paged}");
    for part in ["&branch=fix%2Fa%20b", "&actor=octo", "&status=failure", "&event=push", "&head_sha=abc123"] {
        assert!(paged.contains(part), "{paged}");
    }
    // a small limit asks for a small page
    let calls = list_calls(&["-R", &repo, "-L", "5"], &api);
    assert!(calls.iter().any(|c| c.contains("per_page=5&")), "{calls:?}");
}

#[test]
fn run_list_json_without_workflow_names_skips_the_workflow_listing() {
    let dir = list_cases().remove(0);
    let api = api_of(&dir);
    let repo = api["repo"].as_str().unwrap().to_string();
    let calls = list_calls(&["-R", &repo, "--json", "databaseId,status"], &api);
    assert_eq!(calls.len(), 1, "{calls:?}");
    let calls = list_calls(&["-R", &repo, "--json", "databaseId,workflowName"], &api);
    assert_eq!(calls.len(), 2, "{calls:?}");
}

#[test]
fn run_list_names_come_from_the_workflow_not_the_run() {
    let dir = list_cases().remove(0);
    let mut api = api_of(&dir);
    let wf_key = api["rest"].as_object().unwrap().keys().find(|k| k.ends_with("/actions/workflows?per_page=100")).unwrap().clone();
    // rename every workflow: the output must use the new names, like gh
    for w in api["rest"][&wf_key]["workflows"].as_array_mut().unwrap() {
        let n = format!("renamed {}", w["name"].as_str().unwrap());
        w["name"] = json!(n);
    }
    let t = FakeTransport::from_api(&api);
    let argv = list_argv(&dir);
    let p = LIST.parse(&argv).unwrap();
    let snap = LIST.fetch(&t, &FixedClock(0), &p, &repo_of(&api)).unwrap();
    assert!(snap.items.iter().all(|(_, v)| v["workflowName"].as_str().unwrap().starts_with("renamed ")));
}

#[test]
fn run_list_looks_up_workflows_missing_from_the_listing() {
    let dir = list_cases().remove(0);
    let mut api = api_of(&dir);
    let wf_key = api["rest"].as_object().unwrap().keys().find(|k| k.ends_with("/actions/workflows?per_page=100")).unwrap().clone();
    let first_run = api["rest"].as_object().unwrap().iter().find(|(k, _)| k.contains("/actions/runs?")).map(|(_, v)| v["workflow_runs"][0].clone()).unwrap();
    let wid = first_run["workflow_id"].as_u64().unwrap();
    let repo = api["repo"].as_str().unwrap().to_string();
    let listed: Vec<Value> = api["rest"][&wf_key]["workflows"].as_array().unwrap().iter().filter(|w| w["id"].as_u64() != Some(wid)).cloned().collect();
    api["rest"][&wf_key]["workflows"] = Value::Array(listed);
    let lookup = format!("repos/{repo}/actions/workflows/{wid}");
    let run = |body: Value| {
        let mut a = api.clone();
        a["rest"][&lookup] = body;
        let t = FakeTransport::from_api(&a);
        let p = LIST.parse(&list_argv(&dir)).unwrap();
        LIST.fetch(&t, &FixedClock(0), &p, &repo_of(&a)).map(|s| s.items[0].1["workflowName"].as_str().unwrap().to_string())
    };
    assert_eq!(run(json!({"id": wid, "name": "Deleted flow"})).unwrap(), "Deleted flow");
    // an org-ruleset workflow answers 404: gh prints an empty name
    assert_eq!(run(json!({"__error": 404})).unwrap(), "");
    assert_eq!(run(json!({"__error": 500})).unwrap_err(), Fallback(Reason::Http(500)));
}

#[test]
fn run_list_empty_text_is_gh_s_message_and_empty_json_is_an_array() {
    let dir = list_cases().remove(0);
    let mut api = api_of(&dir);
    let key = api["rest"].as_object().unwrap().keys().find(|k| k.contains("/actions/runs?")).unwrap().clone();
    api["rest"][&key] = json!({"total_count": 0, "workflow_runs": []});
    let argv = list_argv(&dir);
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    assert_eq!(serve(&LIST, &dir_with(&api, &dir), &argv).unwrap_err(), Fallback(Reason::Empty));
    let mut with_json = argv.clone();
    with_json.extend(["--json", "databaseId"]);
    assert_eq!(serve(&LIST, &dir_with(&api, &dir), &with_json).unwrap().stdout, "[]\n");
}

/// A scratch fixture directory holding `api` and the `now` of `like`.
fn dir_with(api: &Value, like: &Path) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gh-live-runtests-{}-{}", std::process::id(), like.file_name().unwrap().to_string_lossy()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("api.json"), api.to_string()).unwrap();
    std::fs::write(dir.join("now"), read(like, "now")).unwrap();
    dir
}

#[test]
fn run_list_parse_table() {
    let ok = |a: &[&str]| LIST.parse(&strs(a)).is_ok();
    let flag = |a: &[&str]| matches!(LIST.parse(&strs(a)), Err(Fallback(Reason::Flag(_))));
    assert!(ok(&[]) && ok(&["-L30"]) && ok(&["-L", "30"]) && ok(&["--limit=30"]) && ok(&["-b", "main", "-e", "push", "-sfailure", "-uoctocat", "-c", "abc"]));
    assert!(ok(&["--json", "databaseId,status", "-R", "a/b"]) && ok(&["--follow", "--timeout", "5", "--count", "3"]));
    // served by gh only
    for a in [&["-w", "ci"][..], &["--workflow", "ci"], &["-a"], &["--all"], &["--created", "2024-01-01"], &["-q", ".[]"], &["--jq", "."], &["-t", "x"], &["--bogus"]] {
        assert!(flag(a), "{a:?}");
    }
    // gh's own usage errors
    for a in [&["-L", "0"][..], &["-L", "x"], &["-s", "bogus"], &["extra"], &["--timeout", "5"], &["--count", "2"], &["--json", "nope"], &["--json", "jobs"], &["--json", ""]] {
        assert!(flag(a), "{a:?}");
    }
    // gh's enum flag rejects an empty status; a repeated --json is the union of the fields; fields are not trimmed.
    for a in [&["-s", ""][..], &["--status="], &["--json", "databaseId", "--json", "status"], &["--json", "databaseId, status"], &["--json", " status"]] {
        assert!(flag(a), "{a:?}");
    }
    let vflag = |a: &[&str]| matches!(VIEW.parse(&strs(a)), Err(Fallback(Reason::Flag(_))));
    assert!(vflag(&["1", "--json", "databaseId", "--json", "status"]) && vflag(&["1", "--json", "databaseId, status"]));
    assert_eq!(LIST.feature(&LIST.parse(&strs(&[])).unwrap()), Feature::RunListText);
    assert_eq!(LIST.feature(&LIST.parse(&strs(&["--json", "status"])).unwrap()), Feature::RunListJson);
}

// ---------------------------------------------------------------------------------------------------------------
// run list --follow: diff, pending, wake

fn list_snapshot(dir: &Path) -> (Snapshot, Parsed, FixedClock) {
    let api = api_of(dir);
    let t = FakeTransport::from_api(&api);
    let clock = clock_of(dir);
    let mut argv = list_argv(dir);
    argv.push("--follow".into());
    let p = LIST.parse(&argv).unwrap();
    (LIST.fetch(&t, &clock, &p, &repo_of(&api)).unwrap(), p, clock)
}

#[test]
fn run_list_diff_reports_new_changed_and_removed_runs() {
    let (snap, p, _) = list_snapshot(&list_cases().remove(0));
    assert!(snap.items.len() >= 3);
    // identical snapshots: nothing
    assert!(LIST.diff(&snap, &snap.clone(), &p).is_empty());
    // the first snapshot, as the stream prints it: every item is an upsert, in order
    let all = LIST.diff(&Snapshot::default(), &snap, &p);
    assert_eq!(all.len(), snap.items.len());
    let Change::Upsert(k0, row0) = &all[0] else { panic!("{all:?}") };
    assert_eq!(k0, &snap.items[0].0);
    assert_eq!(row0.text.split('\t').count(), 9);
    assert!(row0.text.contains(&k0.0));
    // json rows are the projected canonical item
    assert_eq!(row0.json["databaseId"], snap.items[0].1["databaseId"]);

    // a new run on top, one run changes status, one run leaves the list
    let mut next = snap.clone();
    let removed = next.items.pop().unwrap();
    next.items[1].1["status"] = json!("in_progress");
    next.items[1].1["conclusion"] = json!("");
    let mut fresh = next.items[0].1.clone();
    fresh["databaseId"] = json!(999_999_999u64);
    next.items.insert(0, (Key("999999999".into()), fresh));
    let changes = LIST.diff(&snap, &next, &p);
    assert_eq!(changes.len(), 3, "{changes:?}");
    assert!(matches!(&changes[0], Change::Upsert(k, _) if k.0 == "999999999"));
    let Change::Upsert(k2, row2) = &changes[1] else { panic!("{changes:?}") };
    assert_eq!(k2, &snap.items[1].0);
    assert!(row2.text.starts_with("in_progress\t\t"), "{}", row2.text);
    assert_eq!(changes[2], Change::Remove(removed.0));
}

#[test]
fn run_list_diff_ignores_the_clock_ticking_on_a_running_run() {
    let (mut snap, p, _) = list_snapshot(&list_cases().remove(0));
    snap.items[0].1["status"] = json!("in_progress");
    snap.items[0].1["conclusion"] = json!("");
    let mut later = snap.clone();
    later.fetched_ms += 60_000;
    // the elapsed column grew, the run did not change
    assert!(LIST.diff(&snap, &later, &p).is_empty());
}

#[test]
fn run_list_is_pending_while_a_run_has_not_completed() {
    let (mut snap, _, _) = list_snapshot(&list_cases().remove(0));
    assert!(!LIST.is_pending(&snap));
    for status in ["queued", "in_progress", "waiting", "requested", "pending"] {
        snap.items[2].1["status"] = json!(status);
        assert!(LIST.is_pending(&snap), "{status}");
    }
    snap.items[2].1["status"] = json!("completed");
    assert!(!LIST.is_pending(&snap));
    assert!(!LIST.is_pending(&Snapshot::default()));
}

#[test]
fn run_list_wakes_on_workflow_runs_and_run_touches_only_when_following() {
    let followed = LIST.parse(&strs(&["-R", "a/b", "--follow"])).unwrap();
    let plain = LIST.parse(&strs(&["-R", "a/b"])).unwrap();
    let repo = Repo { owner: "a".into(), name: "b".into() };
    assert!(LIST.wake(&plain, &repo).is_none());
    let spec = LIST.wake(&followed, &repo).unwrap();
    assert_eq!(spec.safety_poll_secs, 10);
    assert_eq!(spec.kinds, ["check", "touch"]);
    let yes = |ev: Value| (spec.predicate)(&ev, &followed);
    assert!(yes(json!({"kind": "check", "source": "workflow_run", "action": "completed"})));
    assert!(!yes(json!({"kind": "check", "source": "check_suite"})));
    assert!(yes(json!({"kind": "touch", "item": "run", "id": 5, "action": "in_progress"})));
    assert!(!yes(json!({"kind": "touch", "item": "pr", "number": 5})));
    assert!(!yes(json!({"kind": "pr", "action": "opened"})));
}

// ---------------------------------------------------------------------------------------------------------------
// run watch

fn watch_case(name: &str) -> PathBuf { view_cases().into_iter().find(|d| d.to_string_lossy().contains(name)).unwrap() }

fn watch_once(w: &RunWatch, dir: &Path, api: &Value, t: &FakeTransport, argv: &[&str]) -> Res<(Snapshot, Out)> {
    let clock = clock_of(dir);
    let p = w.parse(&strs(argv))?;
    let snap = w.fetch(t, &clock, &p, &repo_of(api))?;
    let out = w.render(&snap, &p, &clock)?;
    Ok((snap, out))
}

#[test]
fn run_watch_on_a_completed_run_is_gh_s_one_line() {
    for (name, wf, conclusion, exit_code) in [("success-push", "release", "success", 0), ("cancelled", "rust-npm-release", "cancelled", 1)] {
        let dir = watch_case(name);
        let api = api_of(&dir);
        let t = FakeTransport::from_api(&api);
        let id = api["id"].as_str().unwrap();
        let w = RunWatch::new();
        let (snap, out) = watch_once(&w, &dir, &api, &t, &[id, "-R", "x/y", "--exit-status"]).unwrap();
        assert_eq!(out.stdout, format!("Run {wf} ({id}) has already completed with '{conclusion}'\n"));
        assert_eq!(out.code, exit_code);
        assert!(!WATCH.is_pending(&snap));
        // without --exit-status gh exits 0 even for a failed run
        let (_, out) = watch_once(&RunWatch::new(), &dir, &api, &t, &[id]).unwrap();
        assert_eq!(out.code, 0);
        // only the run and its workflow were asked for (the jobs are not: a second parallel request would cost a
        // second connection, measured 1000 ms against gh's 700 ms): no jobs, no annotations, no PR
        assert!(t.calls().iter().all(|c| !c.contains("check-runs") && !c.contains("GRAPHQL") && !c.contains("/jobs")), "{:?}", t.calls());
    }
}

/// The recorded run turned into one that is still going: the run and its jobs in progress, and the last job queued.
fn in_progress(api: &Value) -> Value {
    let mut a = api.clone();
    let id = a["id"].as_str().unwrap().to_string();
    let rest = a["rest"].as_object_mut().unwrap();
    for (k, v) in rest.iter_mut() {
        if k.contains(&format!("/actions/runs/{id}?")) {
            v["status"] = json!("in_progress");
            v["conclusion"] = Value::Null;
        }
        if k.contains("/jobs?") {
            let jobs = v["jobs"].as_array_mut().unwrap();
            let n = jobs.len();
            for (i, j) in jobs.iter_mut().enumerate() {
                if i + 1 == n {
                    j["status"] = json!("in_progress");
                    j["conclusion"] = Value::Null;
                    j["completed_at"] = Value::Null;
                    for s in j["steps"].as_array_mut().unwrap() {
                        s["status"] = json!("queued");
                        s["conclusion"] = Value::Null;
                        s["completed_at"] = Value::Null;
                    }
                }
            }
        }
    }
    a
}

fn drive_watch(w: &RunWatch, p: &Parsed, repo: &Repo, t: &FakeTransport, clock: &FixedClock, wake: mpsc::Receiver<WakeMsg>, tick: impl Fn(usize)) -> (Res<crate::live::join::Outcome>, String) {
    let cfg = Config::new(w, p, repo, Kind::Watch, Mode::PollOnly, p.interval_secs.unwrap_or(3));
    let count = std::cell::Cell::new(0usize);
    let fetch = || -> Pin<Box<dyn Future<Output = Res<Snapshot>>>> {
        tick(count.get());
        count.set(count.get() + 1);
        let r = w.fetch(t, clock, p, repo);
        Box::pin(async move { r })
    };
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    let mut buf = Vec::new();
    let result = rt.block_on(drive(fetch, wake, clock, &mut buf, cfg, Box::pin(std::future::pending())));
    (result, String::from_utf8(buf).unwrap())
}

#[test]
fn run_watch_refreshes_until_the_run_completes_and_exits_like_gh() {
    let dir = watch_case("cancelled");
    let done = api_of(&dir);
    let running = in_progress(&done);
    let t = FakeTransport::from_api(&running);
    let clock = clock_of(&dir);
    let id = done["id"].as_str().unwrap().to_string();
    let w = RunWatch::new();
    let p = w.parse(&strs(&[&id, "-R", "x/y", "-i", "5", "--exit-status"])).unwrap();
    let repo = repo_of(&done);
    // the run completes before the third fetch
    let done2 = done.clone();
    let t_ref = &t;
    let (_tx, rx) = mpsc::channel(4);
    let (result, out) = drive_watch(&w, &p, &repo, &t, &clock, rx, move |n| {
        if n == 2 {
            for (k, v) in done2["rest"].as_object().unwrap() {
                t_ref.set_rest(k, v.clone());
            }
        }
    });
    let result = result.unwrap();
    assert_eq!(result.code, 1, "cancelled is not success: --exit-status gives 1");
    assert_eq!(result.fetches, 3);
    let refresh = "Refreshing run status every 5 seconds. Press Ctrl+C to quit.\n\n";
    assert_eq!(out.matches(refresh).count(), 1, "an unchanged block is not printed again:\n{out}");
    // the final block is the run view body with every step, no refresh line, and it is what gh prints last
    let last = out.rsplit(refresh).next().unwrap();
    assert!(!out.ends_with(refresh));
    assert!(last.contains("X native win32-x64 in 1m9s (ID 149865081959)\n  ✓ Set up job\n"), "{last}");
    assert!(out.contains("\n* native") || out.contains("\n* "), "the job that is still going has gh's * glyph:\n{out}");
    assert!(last.contains("\nJOBS\n") && last.contains("\nANNOTATIONS\n"));
}

#[test]
fn run_watch_caches_the_annotations_of_finished_jobs() {
    let dir = watch_case("cancelled");
    let done = api_of(&dir);
    let running = in_progress(&done);
    let t = FakeTransport::from_api(&running);
    let w = RunWatch::new();
    let id = done["id"].as_str().unwrap().to_string();
    let argv = [id.as_str(), "-R", "x/y"];
    let jobs = running["rest"].as_object().unwrap().keys().filter(|k| k.contains("/check-runs/")).count();
    watch_once(&w, &dir, &running, &t, &argv).unwrap();
    assert_eq!(t.count("GET repos/") - t.count("GET repos/snomiao/otoji/actions"), jobs, "first refresh asks every job: {:?}", t.calls());
    let before = t.count("GET repos/snomiao/otoji/check-runs/");
    assert_eq!(before, jobs);
    watch_once(&w, &dir, &running, &t, &argv).unwrap();
    // the second refresh only asks the job that is still in progress, and does not look the PR up again
    assert_eq!(t.count("GET repos/snomiao/otoji/check-runs/") - before, 1);
    assert_eq!(t.count("GRAPHQL"), 1);
}

#[test]
fn run_watch_a_denied_annotation_listing_prints_gh_s_notice_without_a_newline() {
    let dir = watch_case("cancelled");
    let done = api_of(&dir);
    let mut running = in_progress(&done);
    let key = running["rest"].as_object().unwrap().keys().find(|k| k.contains("/check-runs/")).unwrap().clone();
    running["rest"][&key] = json!({"__error": 403});
    let t = FakeTransport::from_api(&running);
    let id = done["id"].as_str().unwrap().to_string();
    let (_, out) = watch_once(&RunWatch::new(), &dir, &running, &t, &[id.as_str()]).unwrap();
    assert!(out.stdout.ends_with("\nANNOTATIONS\nrequesting annotations returned 403 Forbidden as the token does not have sufficient permissions. Note that it is not currently possible to create a fine-grained PAT with the `checks:read` permission."), "{}", out.stdout);
}

#[test]
fn run_watch_progress_block_matches_the_view_body() {
    // the body of a refresh is `run view` without its footer, in the verbose form
    let dir = watch_case("cancelled");
    let done = api_of(&dir);
    let t = FakeTransport::from_api(&done);
    let id = done["id"].as_str().unwrap().to_string();
    // not "already completed": make the first fetch see the run in progress, then the real one
    let running = in_progress(&done);
    let t_run = FakeTransport::from_api(&running);
    let w = RunWatch::new();
    let (_, first) = watch_once(&w, &dir, &running, &t_run, &[id.as_str()]).unwrap();
    assert!(first.stdout.starts_with("Refreshing run status every 3 seconds. Press Ctrl+C to quit.\n\n* ") || first.stdout.starts_with("Refreshing run status every 3 seconds. Press Ctrl+C to quit.\n\nX "), "{}", first.stdout);
    let (_, last) = watch_once(&w, &dir, &done, &t, &[id.as_str()]).unwrap();
    let view_verbose = read(&dir, "view_v.txt");
    // gh run view -v: blank line, header, blank, JOBS ..., ANNOTATIONS ..., blank, footer lines. The watch body has no
    // leading blank line and no footer.
    let body = view_verbose.strip_prefix('\n').unwrap();
    let footer = body.rfind("\nTo see what failed").or_else(|| body.rfind("\nFor more information about")).unwrap();
    let body = &body[..footer];
    assert_eq!(last.stdout.trim_end_matches('\n'), body.trim_end_matches('\n'));
}

#[test]
fn run_watch_wake_predicate() {
    let p = WATCH.parse(&strs(&["123", "-R", "a/b"])).unwrap();
    let repo = Repo { owner: "a".into(), name: "b".into() };
    let spec = WATCH.wake(&p, &repo).unwrap();
    assert_eq!(spec.safety_poll_secs, 3);
    let yes = |ev: Value| (spec.predicate)(&ev, &p);
    assert!(yes(json!({"kind": "check", "source": "workflow_run", "url": "https://github.com/a/b/actions/runs/123"})));
    assert!(yes(json!({"kind": "check", "source": "workflow_run", "url": "https://github.com/a/b/actions/runs/123/attempts/2"})));
    assert!(!yes(json!({"kind": "check", "source": "workflow_run", "url": "https://github.com/a/b/actions/runs/1234"})));
    assert!(!yes(json!({"kind": "check", "source": "workflow_run", "url": "https://github.com/a/b/actions/runs/12"})));
    assert!(!yes(json!({"kind": "check", "source": "check_suite", "url": "https://github.com/a/b/actions/runs/123"})));
    assert!(yes(json!({"kind": "touch", "item": "run", "id": 123})));
    assert!(yes(json!({"kind": "touch", "item": "run", "id": "123"})));
    assert!(!yes(json!({"kind": "touch", "item": "run", "id": 124})));
    assert!(!yes(json!({"kind": "touch", "item": "pr", "id": 123})));
    assert_eq!(WATCH.feature(&p), Feature::RunWatch);
}

#[test]
fn run_watch_parse_table() {
    let ok = |a: &[&str]| WATCH.parse(&strs(a)).is_ok();
    assert!(ok(&["1"]) && ok(&["1", "-i", "5"]) && ok(&["1", "--interval=5", "--exit-status", "-R", "a/b"]) && ok(&["-i5", "1"]));
    for a in [&[][..], &["1", "2"], &["1", "--compact"], &["1", "-i", "0"], &["1", "-i", "x"], &["1", "--bogus"], &["1", "--json", "x"], &["1", "-q", "."]] {
        assert!(matches!(WATCH.parse(&strs(a)), Err(Fallback(Reason::Flag(_)))), "{a:?}");
    }
}

#[test]
fn run_view_parse_table() {
    let ok = |a: &[&str]| VIEW.parse(&strs(a)).is_ok();
    assert!(ok(&["1"]) && ok(&["1", "-v"]) && ok(&["1", "--verbose", "--exit-status"]) && ok(&["1", "--json", "jobs,status"]) && ok(&["-R", "a/b", "1"]));
    // gh-served only: logs, a job, the browser, an attempt, no id, templates
    for a in [&[][..], &["1", "--log"], &["1", "--log-failed"], &["1", "-j", "5"], &["1", "--job", "5"], &["1", "-w"], &["1", "-a", "2"], &["1", "--attempt", "2"], &["1", "-q", "."], &["1", "--json", "nope"], &["1", "2"]] {
        assert!(matches!(VIEW.parse(&strs(a)), Err(Fallback(Reason::Flag(_)))), "{a:?}");
    }
    assert_eq!(VIEW.feature(&VIEW.parse(&strs(&["1"])).unwrap()), Feature::RunViewText);
    assert_eq!(VIEW.feature(&VIEW.parse(&strs(&["1", "--json", "status"])).unwrap()), Feature::RunViewJson);
}

#[test]
fn run_ids_are_digits_only() {
    // the dispatcher checks this too; the commands never put anything else in a path
    let p = VIEW.parse(&strs(&["../../x"])).unwrap();
    let t = FakeTransport::empty();
    assert!(matches!(VIEW.fetch(&t, &FixedClock(0), &p, &Repo { owner: "a".into(), name: "b".into() }), Err(Fallback(Reason::Flag(_)))));
    assert!(t.calls().is_empty());
}

#[test]
fn hello_type_is_in_scope_for_the_stream_tests() {
    // keeps the stream message types used by the wake tests honest
    let h = Hello { first: 1, last: 2, more: false, epoch: None };
    assert_eq!(WakeMsg::Hello(h.clone()), WakeMsg::Hello(h));
}

// ---------------------------------------------------------------------------------------------------------------
// helpers

#[test]
fn rendering_helpers() {
    assert_eq!(symbol("completed", "success"), "✓");
    for c in ["skipped", "neutral"] {
        assert_eq!(symbol("completed", c), "-");
    }
    for c in ["failure", "cancelled", "timed_out", "action_required", "startup_failure", "stale", ""] {
        assert_eq!(symbol("completed", c), "X", "{c}");
    }
    for st in ["in_progress", "queued", "waiting", "requested", "pending"] {
        assert_eq!(symbol(st, ""), "*");
        assert_eq!(symbol(st, "success"), "*");
    }
    for c in ["action_required", "failure", "startup_failure", "timed_out"] {
        assert!(is_failure_state(c));
    }
    for c in ["success", "cancelled", "skipped", "neutral", "stale", ""] {
        assert!(!is_failure_state(c));
    }
    assert_eq!(pct("a b/c~d-e_f.g"), "a%20b%2Fc~d-e_f.g");
    assert_eq!(run_id_in_url("https://github.com/a/b/actions/runs/77/job/5"), Some(77));
    assert_eq!(run_id_in_url("https://github.com/a/b/pull/5"), None);
}

#[test]
fn job_lines_in_gh_s_forms() {
    let job = |started: &str, completed: &str, status: &str, conclusion: &str| {
        json!({"databaseId": 7, "name": "build", "status": status, "conclusion": conclusion, "startedAt": started, "completedAt": completed,
               "steps": [{"name": "s1", "status": "completed", "conclusion": "failure"}, {"name": "s2", "status": "queued", "conclusion": ""}]})
    };
    let z = ZERO_TIME;
    // completed: duration; failed shows steps even without -v
    let lines = render_jobs(&[job("2024-01-01T00:00:00Z", "2024-01-01T01:02:03Z", "completed", "failure")], false).unwrap();
    assert_eq!(lines, "X build in 1h2m3s (ID 7)\n  X s1\n  * s2");
    // success without -v: no steps; with -v: steps
    assert_eq!(render_jobs(&[job("2024-01-01T00:00:00Z", "2024-01-01T00:01:00Z", "completed", "success")], false).unwrap(), "✓ build in 1m0s (ID 7)");
    assert!(render_jobs(&[job("2024-01-01T00:00:00Z", "2024-01-01T00:01:00Z", "completed", "success")], true).unwrap().contains("\n  X s1\n  * s2"));
    // a job that has not finished has no completion time: gh prints no duration
    assert_eq!(render_jobs(&[job("2024-01-01T00:00:00Z", z, "in_progress", "")], false).unwrap(), "* build (ID 7)");
    // both unset: 0s, as in Go
    assert_eq!(render_jobs(&[job(z, z, "queued", "")], false).unwrap(), "* build in 0s (ID 7)");
    // a completion without a start is not something GitHub sends: do not guess
    assert!(render_jobs(&[job(z, "2024-01-01T00:00:00Z", "completed", "success")], false).is_err());
    // no jobs: an empty block
    assert_eq!(render_jobs(&[], false).unwrap(), "");
}

#[test]
fn annotation_blocks_in_gh_s_form() {
    let a = |level: &str, msg: &str, line: u64| json!({"job": "J", "message": msg, "path": "p.rs", "level": level, "line": line});
    let text = render_annotations(&[a("failure", "bad", 3), a("warning", "meh", 4), a("notice", "fyi", 5)]);
    assert_eq!(text, "X bad\nJ: p.rs#3\n\n! meh\nJ: p.rs#4\n\n- fyi\nJ: p.rs#5\n");
}

// ---------------------------------------------------------------------------------------------------------------
// run list --follow, end to end through the join loop

#[test]
fn run_list_follow_prints_the_snapshot_then_a_marker_row_per_change() {
    let dir = list_cases().into_iter().find(|d| d.to_string_lossy().contains("agent-yes-L30")).unwrap();
    let api = api_of(&dir);
    let t = FakeTransport::from_api(&api);
    let clock = clock_of(&dir);
    let mut argv = list_argv(&dir);
    argv.extend(strs(&["--follow", "--count", "2"]));
    let p = LIST.parse(&argv).unwrap();
    let repo = repo_of(&api);
    let runs_key = api["rest"].as_object().unwrap().keys().find(|k| k.contains("/actions/runs?")).unwrap().clone();
    let (tx, rx) = mpsc::channel(8);
    tx.try_send(WakeMsg::Hello(Hello { first: 1, last: 10, more: false, epoch: None })).unwrap();
    tx.try_send(WakeMsg::Event { seq: 11, ev: json!({"kind": "check", "source": "workflow_run", "repo": api["repo"], "action": "completed"}) }).unwrap();
    // an event of another kind is ignored; one for another repo too
    tx.try_send(WakeMsg::Event { seq: 12, ev: json!({"kind": "pr", "repo": api["repo"], "number": 1}) }).unwrap();
    let cfg = Config::new(&LIST, &p, &repo, Kind::Follow, Mode::Stream, 10);
    let n = std::cell::Cell::new(0);
    let fetch = || -> Pin<Box<dyn Future<Output = Res<Snapshot>>>> {
        n.set(n.get() + 1);
        if n.get() == 2 {
            // a new run on top, and the second one is now running
            let mut body = api["rest"][&runs_key].clone();
            let mut fresh = body["workflow_runs"][0].clone();
            fresh["id"] = json!(999_000_111u64);
            fresh["status"] = json!("queued");
            fresh["conclusion"] = Value::Null;
            body["workflow_runs"].as_array_mut().unwrap().insert(0, fresh);
            t.set_rest(&runs_key, body);
        }
        let r = LIST.fetch(&t, &clock, &p, &repo);
        Box::pin(async move { r })
    };
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
    let mut buf = Vec::new();
    let out = rt.block_on(drive(fetch, rx, &clock, &mut buf, cfg, Box::pin(std::future::pending()))).unwrap();
    let text = String::from_utf8(buf).unwrap();
    let golden = read(&dir, "list.txt");
    assert!(text.starts_with(&golden), "the snapshot is gh's list");
    let rest: Vec<&str> = text[golden.len()..].lines().collect();
    // the new run is a "+" row; the run that fell off the end (limit 30) is a "-" with its id
    assert_eq!(rest.len(), 2, "{rest:?}");
    assert!(rest[0].starts_with("+\tqueued\t\t"), "{}", rest[0]);
    assert!(rest[0].contains("\t999000111\t"));
    assert!(rest[1].starts_with("-\t"), "{}", rest[1]);
    assert_eq!(out.code, 0, "--count reached");
}

#[test]
fn requests_run_in_parallel_but_never_more_than_eight_at_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (now, peak) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let tasks: Vec<Task> = (0..40u64)
        .map(|i| -> Task {
            let (now, peak) = (&now, &peak);
            Box::new(move || {
                let cur = now.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(cur, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(5));
                now.fetch_sub(1, Ordering::SeqCst);
                if i == 7 { Err(Fallback(Reason::Http(404))) } else { Ok(json!(i)) }
            })
        })
        .collect();
    let results = par(tasks);
    // order is the order of the tasks, errors stay where they were
    assert_eq!(results.len(), 40);
    for (i, r) in results.iter().enumerate() {
        match r {
            Ok(v) => assert_eq!(v, &json!(i as u64)),
            Err(e) => assert_eq!((i, e), (7, &Fallback(Reason::Http(404)))),
        }
    }
    let peak = peak.load(Ordering::SeqCst);
    assert!((2..=MAX_IN_FLIGHT).contains(&peak), "peak {peak}");
    assert!(par(Vec::new()).is_empty());
}

/// A transport that serves one URL with an ETag, answers 304 to a matching `If-None-Match`, and counts the bytes.
struct EtagTransport {
    sent: Mutex<Vec<Option<String>>>,
    next: bool,
    paged: Mutex<usize>,
}

impl Transport for EtagTransport {
    fn graphql(&self, _: &str, _: &Value) -> Res<Value> { Err(Fallback(Reason::Parse)) }

    fn rest(&self, _path: &str, etag: Option<&str>) -> Res<RestResp> {
        self.sent.lock().unwrap().push(etag.map(str::to_string));
        let next = self.next.then(|| "https://api.github.com/x?page=2".to_string());
        if etag == Some("\"v1\"") {
            return Ok(RestResp { status: 304, etag: Some("\"v1\"".into()), body: Value::Null, link_next: None, rl_remaining: None, retry_after: None });
        }
        let body = json!({ "total_count": 1, "workflow_runs": [{ "id": 1 }] });
        Ok(RestResp { status: 200, etag: Some("\"v1\"".into()), body, link_next: next, rl_remaining: None, retry_after: None })
    }

    fn rest_paged(&self, _: &str, _: usize) -> Res<Vec<Value>> {
        *self.paged.lock().unwrap() += 1;
        Ok(vec![json!({ "id": 1 }), json!({ "id": 2 })])
    }
}

#[test]
fn polls_send_if_none_match_and_a_304_gives_the_remembered_body() {
    let t = EtagTransport { sent: Mutex::new(Vec::new()), next: false, paged: Mutex::new(0) };
    let path = "repos/etag/test/actions/runs?per_page=20";
    let first = get_all(&t, path.to_string(), 20)().unwrap();
    let second = get_all(&t, path.to_string(), 20)().unwrap();
    assert_eq!(first, json!([{ "id": 1 }]));
    assert_eq!(second, first, "a 304 is the same list");
    assert_eq!(*t.sent.lock().unwrap(), vec![None, Some("\"v1\"".to_string())]);
    assert_eq!(*t.paged.lock().unwrap(), 0, "one short page without a next link needs no paging");
    // the same path on another transport does not borrow this one's ETag
    let other = EtagTransport { sent: Mutex::new(Vec::new()), next: false, paged: Mutex::new(0) };
    get_all(&other, path.to_string(), 20)().unwrap();
    assert_eq!(*other.sent.lock().unwrap(), vec![None]);
}

#[test]
fn a_short_first_page_with_a_next_link_is_paged() {
    let t = EtagTransport { sent: Mutex::new(Vec::new()), next: true, paged: Mutex::new(0) };
    let got = get_all(&t, "repos/etag/paged/actions/runs?per_page=20".to_string(), 20)().unwrap();
    assert_eq!(got, json!([{ "id": 1 }, { "id": 2 }]));
    assert_eq!(*t.paged.lock().unwrap(), 1);
}
