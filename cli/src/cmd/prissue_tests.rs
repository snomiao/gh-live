//! Tests of `pr list`, `pr view`, `issue list` and `issue view` (lane D).
//!
//! The main test replays real gh 2.102.0 runs: every `cli/tests/fixtures/{pr,issue}/<case>.json` holds the gh
//! arguments and the GraphQL exchanges gh made (variables, query with white space removed, response), and
//! `<case>.out` is gh's stdout byte for byte (captured into a pipe, `NO_COLOR` set). A `FakeTransport` serves the
//! responses; the command's own `parse`, `fetch` and `render` must produce that stdout, send the same variables
//! and (for `--json` and the lists) the same query text. Cases named `fallback_*` must hand over to gh.
//!
//! The recorded repositories are snomiao/otoji, snomiao/agent-yes, cli/cli and home-assistant/core (public data).

use crate::cmd::{issue, pr};
use crate::compat::registry;
use crate::compat::types::{Change, Command, Fallback, Key, Parsed, Reason, Repo, Res, Snapshot, Transport};
use crate::render::time::FixedClock;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Mutex;

fn fixtures(group: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(group)
}

fn squash(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

struct Recorded {
    op: Option<String>,
    variables: Value,
    query: String,
    response: Value,
    used: bool,
}

/// Replays recorded exchanges. A request is matched to the first unused recording with the same operation name
/// (the two parallel requests of the text views arrive in any order). A response with `errors` behaves like the
/// real transport: `Fallback(Parse)`. Problems (no recording, other variables, other query text) are collected
/// instead of panicking, because a request may run on a worker thread.
struct FakeTransport {
    recorded: Mutex<Vec<Recorded>>,
    problems: Mutex<Vec<String>>,
    compare_queries: bool,
}

impl FakeTransport {
    fn load(rec: &Value, compare_queries: bool) -> FakeTransport {
        let recorded = rec["requests"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| Recorded {
                op: r["op"].as_str().map(str::to_string),
                variables: r["variables"].clone(),
                query: r["query"].as_str().unwrap_or("").to_string(),
                response: r["response"].clone(),
                used: false,
            })
            .collect();
        FakeTransport { recorded: Mutex::new(recorded), problems: Mutex::new(Vec::new()), compare_queries }
    }

    fn problem(&self, text: String) {
        self.problems.lock().unwrap().push(text);
    }
}

impl Transport for FakeTransport {
    fn graphql(&self, query: &str, vars: &Value) -> Res<Value> {
        let op = query.split("query ").nth(1).and_then(|s| s.split(|c: char| !c.is_alphanumeric()).next()).unwrap_or("").to_string();
        let mut recorded = self.recorded.lock().unwrap();
        let Some(r) = recorded.iter_mut().find(|r| !r.used && r.op.as_deref() == Some(op.as_str())) else {
            drop(recorded);
            self.problem(format!("no recording left for {op}"));
            return Err(Fallback(Reason::Http(0)));
        };
        r.used = true;
        if &r.variables != vars {
            self.problem(format!("{op}: variables {vars} differ from gh's {}", r.variables));
        }
        if self.compare_queries && squash(query) != r.query {
            self.problem(format!("{op}: query differs from gh's\n ours: {}\n  gh : {}", squash(query), r.query));
        }
        if r.response.get("errors").is_some() {
            return Err(Fallback(Reason::Parse));
        }
        Ok(r.response["data"].clone())
    }

    fn rest(&self, _path: &str, _etag: Option<&str>) -> Res<crate::compat::types::RestResp> {
        self.problem("unexpected REST call".into());
        Err(Fallback(Reason::Http(0)))
    }

    fn rest_paged(&self, _path: &str, _max_items: usize) -> Res<Vec<Value>> {
        self.problem("unexpected REST call".into());
        Err(Fallback(Reason::Http(0)))
    }
}

fn repo_of(p: &Parsed) -> Repo {
    let (owner, name) = p.repo.as_deref().expect("-R in the recorded args").split_once('/').unwrap();
    Repo { owner: owner.into(), name: name.into() }
}

/// The whole pipeline of one command over a transport: parse, fetch, render.
fn run(cmd: &dyn Command, argv: &[String], t: &dyn Transport) -> Res<(Parsed, Snapshot, String)> {
    let p = cmd.parse(argv)?;
    let snap = cmd.fetch(t, &FixedClock(0), &p, &repo_of(&p))?;
    let out = cmd.render(&snap, &p, &FixedClock(0))?;
    Ok((p, snap, out.stdout))
}

fn command(group: &str, sub: &str) -> &'static dyn Command {
    registry::lookup(group, sub).expect("registered")
}

/// Replay every case of a fixture directory; returns how many ran and the failures.
fn replay_dir(group: &str) -> (usize, Vec<String>) {
    let mut failures = Vec::new();
    let mut count = 0;
    let mut files: Vec<_> = std::fs::read_dir(fixtures(group)).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e == "json")).collect();
    files.sort();
    for path in files {
        let case = path.file_stem().unwrap().to_string_lossy().to_string();
        let rec: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let args: Vec<String> = rec["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect();
        let golden = std::fs::read(path.with_extension("out")).unwrap();
        let golden = String::from_utf8(golden).unwrap();
        let cmd = command(&args[0], &args[1]);
        let text_view = case.contains("_view_text_");
        let t = FakeTransport::load(&rec, !text_view);
        let result = run(cmd, &args[2..], &t);
        count += 1;
        let mut fail = |msg: String| failures.push(format!("{case}: {msg}"));
        let problems = t.problems.lock().unwrap().clone();
        if case.starts_with("fallback_") {
            if result.is_ok() { fail("served, but gh must handle it".into()); }
            continue;
        }
        if !problems.is_empty() {
            fail(problems.join("\n"));
            continue;
        }
        let json_mode = args.iter().any(|a| a == "--json");
        match result {
            Err(Fallback(Reason::Empty)) if golden.is_empty() && !json_mode => {}
            Err(f) => fail(format!("fell back: {}", f.0)),
            Ok((_, _, stdout)) => {
                if stdout != golden {
                    let at = stdout.chars().zip(golden.chars()).position(|(a, b)| a != b).unwrap_or(stdout.len().min(golden.len()));
                    let around = |s: &str| s.chars().skip(at.saturating_sub(40)).take(120).collect::<String>();
                    fail(format!("stdout differs at char {at}\n ours: {:?}\n  gh : {:?}", around(&stdout), around(&golden)));
                } else if golden.is_empty() {
                    fail("an empty text list must fall back".into());
                }
            }
        }
        if !t.recorded.lock().unwrap().iter().all(|r| r.used) {
            fail("did not make every request gh made".into());
        }
    }
    (count, failures)
}

#[test]
fn pr_goldens_replay_byte_for_byte() {
    let (count, failures) = replay_dir("pr");
    assert!(count >= 85, "only {count} pr cases found");
    assert!(failures.is_empty(), "{} of {count} failed:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn issue_goldens_replay_byte_for_byte() {
    let (count, failures) = replay_dir("issue");
    assert!(count >= 50, "only {count} issue cases found");
    assert!(failures.is_empty(), "{} of {count} failed:\n{}", failures.len(), failures.join("\n"));
}

// ---------------------------------------------------------------------------------------------------------------
// Argument tables

fn argv(s: &str) -> Vec<String> {
    s.split_whitespace().map(str::to_string).collect()
}

fn served(cmd: &dyn Command, s: &str) -> Parsed {
    cmd.parse(&argv(s)).unwrap_or_else(|f| panic!("{s}: expected to be served, got {}", f.0))
}

fn handed_over(cmd: &dyn Command, s: &str) {
    assert!(cmd.parse(&argv(s)).is_err(), "{s}: expected gh to handle it");
}

#[test]
fn pr_list_arguments() {
    let c = &pr::LIST;
    for s in ["", "-L30", "-L 30", "--limit=30", "--limit 30", "-sopen", "-s open", "--state=open", "-R a/b", "-B main", "--base main", "-H feat/x", "--head feat/x", "--json number,title", "-R a/b -L5 --json number", "--follow", "--follow --timeout 5 --count 3"] {
        served(c, s);
    }
    let p = served(c, "-R a/b -L5 -B main --json number,title");
    assert_eq!((p.repo.as_deref(), p.limit, p.raw.value("base")), (Some("a/b"), Some(5), Some("main")));
    assert_eq!(c.feature(&p), crate::compat::types::Feature::PrListJson);
    assert_eq!(c.feature(&served(c, "")), crate::compat::types::Feature::PrListText);
    for s in [
        "-q .", "--jq .", "-t x", "-w", "--web", "-S x", "--search x", "-A me", "--author me", "-a me", "-l bug", "--label bug", "-d", "--draft",
        "--app dependabot", "-s merged", "-s closed", "-s all", "-H owner:branch", "--json bogus", "--json number,bogus", "--json number --json title",
        "-L 0", "-L x", "-L -1", "--bogus", "-x", "12", "--timeout 5", "--count 2", "--json", "-s",
    ] {
        handed_over(c, s);
    }
}

#[test]
fn issue_list_arguments() {
    let c = &issue::LIST;
    for s in ["", "-L30", "-sopen", "-R a/b", "--json number,labels,stateReason", "--follow"] {
        served(c, s);
    }
    assert_eq!(c.feature(&served(c, "--json number")), crate::compat::types::Feature::IssueListJson);
    for s in ["-l bug", "-A me", "-a me", "-m 1", "-S x", "-s closed", "-s all", "--mention x", "--type Bug", "-w", "-B main", "-H x", "--json assignedActors", "--json comments", "7"] {
        handed_over(c, s);
    }
}

#[test]
fn view_arguments() {
    for c in [&pr::VIEW as &dyn Command, &issue::VIEW] {
        for s in ["7", "12 -R a/b", "-R a/b 12", "7 --json number,title", "--json=number 7", "https://example.test/o/r/pull/7"] {
            served(c, s);
        }
        // a URL the dispatcher did not turn into a number is not fetched
        let url = served(c, "https://example.test/o/r/pull/7 -R a/b");
        assert!(c.fetch(&Scripted { main: Err(Fallback(Reason::Parse)), projects: Err(Fallback(Reason::Parse)) }, &FixedClock(0), &url, &Repo { owner: "a".into(), name: "b".into() }).is_err());
        for s in ["", "-R a/b", "7 8", "feature-branch", "#7", "0", "-7", "7x", "7 -c", "7 --comments", "7 -w", "7 --web", "7 --json bogus", "7 --json number --json title", "7 -q .", "7 --follow"] {
            handed_over(c, s);
        }
    }
    // fields only a pr has
    served(&pr::VIEW, "7 --json statusCheckRollup,mergeable,reviewDecision,latestReviews,reviewRequests,mergedBy,headRepository");
    handed_over(&issue::VIEW, "7 --json mergeable");
    // not served by the spec
    for f in ["comments", "reviews", "commits", "files", "closingIssuesReferences", "projectCards", "projectItems", "reactionGroups", "autoMergeRequest", "fullDatabaseId", "potentialMergeCommit", "mergeCommit"] {
        handed_over(&pr::VIEW, &format!("7 --json {f}"));
    }
    for f in ["comments", "assignedActors", "issueType", "subIssues", "parent", "blockedBy", "blocking", "projectItems", "isPinned"] {
        handed_over(&issue::VIEW, &format!("7 --json {f}"));
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Rendering and follow

fn snapshot(items: Vec<(&str, Value)>) -> Snapshot {
    Snapshot { items: items.into_iter().map(|(k, v)| (Key(k.into()), v)).collect(), fetched_ms: 0 }
}

fn pr_item(number: u64, title: &str, state: &str, draft: bool) -> Value {
    json!({
        "number": number, "title": title, "state": state, "url": format!("https://github.com/o/r/pull/{number}"),
        "headRefName": "feat", "headRepositoryOwner": { "id": "X", "login": "o", "name": "" }, "isCrossRepository": false,
        "isDraft": draft, "createdAt": "2026-01-02T03:04:05Z",
    })
}

#[test]
fn empty_lists() {
    let empty = snapshot(vec![]);
    let text = served(&pr::LIST, "");
    assert_eq!(pr::LIST.render(&empty, &text, &FixedClock(0)).unwrap_err().0, Reason::Empty);
    let json = served(&pr::LIST, "--json number");
    assert_eq!(pr::LIST.render(&empty, &json, &FixedClock(0)).unwrap().stdout, "[]\n");
    let json = served(&issue::LIST, "--json number");
    assert_eq!(issue::LIST.render(&empty, &json, &FixedClock(0)).unwrap().stdout, "[]\n");
    assert_eq!(issue::LIST.render(&empty, &served(&issue::LIST, ""), &FixedClock(0)).unwrap_err().0, Reason::Empty);
}

#[test]
fn text_rows_show_draft_state_and_clean_titles() {
    let s = snapshot(vec![("2", pr_item(2, "  a \t title\n", "OPEN", true)), ("1", pr_item(1, "x", "MERGED", true))]);
    let out = pr::LIST.render(&s, &served(&pr::LIST, ""), &FixedClock(0)).unwrap();
    assert_eq!(out.stdout, "2\ta title\tfeat\tDRAFT\t2026-01-02T03:04:05Z\n1\tx\tfeat\tMERGED\t2026-01-02T03:04:05Z\n");
}

#[test]
fn follow_diff_reports_new_changed_and_gone_items() {
    let p = served(&pr::LIST, "--follow");
    let a = snapshot(vec![("2", pr_item(2, "two", "OPEN", false)), ("1", pr_item(1, "one", "OPEN", false))]);
    let b = snapshot(vec![("3", pr_item(3, "three", "OPEN", false)), ("2", pr_item(2, "two edited", "OPEN", false))]);
    let changes = pr::LIST.diff(&a, &b, &p);
    assert_eq!(changes.len(), 3);
    match (&changes[0], &changes[1], &changes[2]) {
        (Change::Upsert(k3, r3), Change::Upsert(k2, r2), Change::Remove(k1)) => {
            assert_eq!((k3.0.as_str(), k2.0.as_str(), k1.0.as_str()), ("3", "2", "1"));
            assert_eq!(r3.text, "3\tthree\tfeat\tOPEN\t2026-01-02T03:04:05Z");
            assert_eq!(r2.text, "2\ttwo edited\tfeat\tOPEN\t2026-01-02T03:04:05Z");
        }
        other => panic!("{other:?}"),
    }
    assert!(pr::LIST.diff(&a, &a.clone(), &p).is_empty());
    // a PR that closes or merges leaves the open set: that is a Remove, not a changed row
    let c = snapshot(vec![("2", pr_item(2, "two", "OPEN", false))]);
    assert_eq!(pr::LIST.diff(&a, &c, &p), vec![Change::Remove(Key("1".into()))]);
}

#[test]
fn follow_json_rows_are_canonical_projections() {
    let p = served(&pr::LIST, "--follow --json number,title");
    let a = snapshot(vec![("1", pr_item(1, "one", "OPEN", false))]);
    let b = snapshot(vec![("1", pr_item(1, "uno", "CLOSED", false))]);
    let changes = pr::LIST.diff(&a, &b, &p);
    assert_eq!(changes.len(), 1);
    let Change::Upsert(_, row) = &changes[0] else { panic!() };
    assert_eq!(row.json, json!({ "number": 1, "title": "uno" }));
    // a change in a field that was not asked for is not a change
    let c = snapshot(vec![("1", pr_item(1, "one", "CLOSED", false))]);
    assert!(pr::LIST.diff(&a, &c, &p).is_empty());
    // the first snapshot of join is made of diff(empty, snapshot)
    assert_eq!(pr::LIST.diff(&Snapshot::default(), &a, &p).len(), 1);
}

#[test]
fn issue_follow_rows_track_labels_and_update_time() {
    let p = served(&issue::LIST, "--follow");
    let issue_item = |labels: &[&str], updated: &str| {
        json!({ "number": 5, "title": "t", "url": "u", "state": "OPEN", "stateReason": "", "updatedAt": updated,
                "labels": labels.iter().map(|l| json!({ "id": "", "name": l, "description": "", "color": "" })).collect::<Vec<_>>() })
    };
    let a = snapshot(vec![("5", issue_item(&[], "2026-01-01T00:00:00Z"))]);
    let b = snapshot(vec![("5", issue_item(&["bug", "ui"], "2026-01-02T00:00:00Z"))]);
    let changes = issue::LIST.diff(&a, &b, &p);
    let Change::Upsert(_, row) = &changes[0] else { panic!("{changes:?}") };
    assert_eq!(row.text, "5\tOPEN\tt\tbug, ui\t2026-01-02T00:00:00Z");
}

#[test]
fn wake_predicates() {
    let ev = |v: Value| v;
    let pr_text = served(&pr::LIST, "--follow");
    let spec = pr::LIST.wake(&pr_text, &Repo { owner: "o".into(), name: "r".into() }).unwrap();
    assert_eq!(spec.safety_poll_secs, 60);
    assert!(spec.kinds.contains(&"pr") && spec.kinds.contains(&"touch") && !spec.kinds.contains(&"comment"));
    assert!((spec.predicate)(&ev(json!({ "kind": "pr", "action": "opened" })), &pr_text));
    assert!((spec.predicate)(&ev(json!({ "kind": "touch", "item": "pr", "action": "edited" })), &pr_text));
    assert!(!(spec.predicate)(&ev(json!({ "kind": "touch", "item": "issue" })), &pr_text));
    assert!(!(spec.predicate)(&ev(json!({ "kind": "comment", "on": "pr" })), &pr_text));
    assert!(!(spec.predicate)(&ev(json!({ "kind": "check" })), &pr_text));
    // with updatedAt requested, comments and reviews on PRs matter as well
    let upd = served(&pr::LIST, "--follow --json number,updatedAt");
    let spec = pr::LIST.wake(&upd, &Repo { owner: "o".into(), name: "r".into() }).unwrap();
    assert!(spec.kinds.contains(&"comment") && spec.kinds.contains(&"review"));
    assert!((spec.predicate)(&ev(json!({ "kind": "comment", "on": "pr" })), &upd));
    assert!(!(spec.predicate)(&ev(json!({ "kind": "comment", "on": "issue" })), &upd));
    assert!((spec.predicate)(&ev(json!({ "kind": "review" })), &upd));

    let is = served(&issue::LIST, "--follow");
    let spec = issue::LIST.wake(&is, &Repo { owner: "o".into(), name: "r".into() }).unwrap();
    assert!((spec.predicate)(&ev(json!({ "kind": "issue", "action": "labeled" })), &is));
    assert!((spec.predicate)(&ev(json!({ "kind": "comment", "on": "issue" })), &is));
    assert!((spec.predicate)(&ev(json!({ "kind": "touch", "item": "issue" })), &is));
    assert!((spec.predicate)(&ev(json!({ "kind": "touch", "item": "comment", "on": "issue" })), &is));
    assert!(!(spec.predicate)(&ev(json!({ "kind": "comment", "on": "pr" })), &is));
    assert!(!(spec.predicate)(&ev(json!({ "kind": "pr" })), &is));
    // views are not watchable
    let v = served(&pr::VIEW, "7");
    assert!(pr::VIEW.wake(&v, &Repo { owner: "o".into(), name: "r".into() }).is_none());
    assert!(issue::VIEW.wake(&served(&issue::VIEW, "7"), &Repo { owner: "o".into(), name: "r".into() }).is_none());
}

#[test]
fn pr_view_pending_while_mergeability_is_computed() {
    let s = snapshot(vec![("1", json!({ "state": "OPEN", "mergeable": "UNKNOWN" }))]);
    assert!(pr::VIEW.is_pending(&s));
    assert!(!pr::VIEW.is_pending(&snapshot(vec![("1", json!({ "state": "MERGED", "mergeable": "UNKNOWN" }))])));
    assert!(!pr::VIEW.is_pending(&snapshot(vec![("1", json!({ "state": "OPEN", "mergeable": "MERGEABLE" }))])));
    assert!(!pr::LIST.is_pending(&s) && !issue::LIST.is_pending(&s) && !issue::VIEW.is_pending(&s));
}

// ---------------------------------------------------------------------------------------------------------------
// The text views, from synthesized data (the goldens cover the common shapes)

fn view_node() -> Value {
    json!({
        "url": "https://github.com/o/r/pull/7", "number": 7, "title": "T", "state": "OPEN", "body": "", "isDraft": false,
        "author": { "login": "me", "id": "U1", "name": "Me" }, "autoMergeRequest": null, "additions": 3, "deletions": 1,
        "reviewRequests": { "nodes": [] }, "reviews": { "nodes": [], "pageInfo": { "hasNextPage": false, "endCursor": null } },
        "assignees": { "nodes": [], "totalCount": 0 }, "labels": { "nodes": [], "totalCount": 0 }, "milestone": null,
        "projectItems": { "nodes": [] }, "id": "PR_x",
    })
}

fn view(node: &Value) -> Res<String> {
    let p = served(&pr::VIEW, "7");
    let s = snapshot(vec![("7", node.clone())]);
    pr::VIEW.render(&s, &p, &FixedClock(0)).map(|o| o.stdout)
}

fn review(login: &str, state: &str) -> Value {
    json!({ "author": { "login": login }, "state": state })
}

fn user_request(login: &str, name: &str) -> Value {
    json!({ "requestedReviewer": { "__typename": "User", "login": login, "name": name } })
}

#[test]
fn pr_view_text_minimal() {
    assert_eq!(
        view(&view_node()).unwrap(),
        "title:\tT\nstate:\tOPEN\nauthor:\tme (Me)\nlabels:\t\nassignees:\t\nreviewers:\t\nprojects:\t\nmilestone:\t\nnumber:\t7\nurl:\thttps://github.com/o/r/pull/7\nadditions:\t3\ndeletions:\t1\nauto-merge:\tdisabled\n--\n\n"
    );
}

#[test]
fn pr_view_text_draft_bot_milestone_auto_merge_and_body() {
    let mut n = view_node();
    n["isDraft"] = json!(true);
    n["author"] = json!({ "login": "dependabot" });
    n["milestone"] = json!({ "number": 1, "title": "v1", "description": "", "dueOn": null });
    n["autoMergeRequest"] = json!({ "mergeMethod": "SQUASH", "enabledBy": { "login": "me" } });
    n["body"] = json!("line1\nline2");
    let out = view(&n).unwrap();
    assert!(out.contains("state:\tDRAFT\nauthor:\tdependabot\n"), "{out}");
    assert!(out.contains("milestone:\tv1\n") && out.contains("auto-merge:\tenabled\tme\tsquash\n"), "{out}");
    assert!(out.ends_with("--\nline1\nline2\n"), "{out}");
    // a merged draft is MERGED, not DRAFT
    n["state"] = json!("MERGED");
    assert!(view(&n).unwrap().contains("state:\tMERGED\n"));
    // a null author (a deleted account) prints an empty name
    n["author"] = Value::Null;
    assert!(view(&n).unwrap().contains("author:\t\n"));
}

#[test]
fn pr_view_text_labels_and_assignees() {
    let mut n = view_node();
    n["labels"] = json!({ "nodes": [{ "name": "bug" }, { "name": "Alpha" }, { "name": "ui" }], "totalCount": 5 });
    n["assignees"] = json!({ "nodes": [{ "login": "a", "name": "Aa" }, { "login": "Copilot", "name": "" }, { "login": "b", "name": "" }], "totalCount": 3 });
    let out = view(&n).unwrap();
    assert!(out.contains("labels:\tAlpha, bug, ui, …\n"), "{out}");
    assert!(out.contains("assignees:\ta (Aa), Copilot (AI), b\n"), "{out}");
}

#[test]
fn pr_view_text_reviewers_follow_gh_rules() {
    let mut n = view_node();
    n["reviews"]["nodes"] = json!([
        review("alice", "APPROVED"), review("me", "COMMENTED"), review("alice", "CHANGES_REQUESTED"), review("bob", "PENDING"),
        review("copilot-pull-request-reviewer", "COMMENTED"), review("carol", "DISMISSED"), json!({ "author": null, "state": "COMMENTED" }),
    ]);
    n["reviewRequests"]["nodes"] = json!([
        user_request("dave", "Dave D"), user_request("carol", ""),
        json!({ "requestedReviewer": { "__typename": "Team", "name": "Core", "slug": "core", "organization": { "login": "org" } } }),
        json!({ "requestedReviewer": { "__typename": "Bot", "login": "robo" } }),
    ]);
    let out = view(&n).unwrap();
    // reviews by the author are ignored, a PENDING review is not shown, a request replaces the review state,
    // completed reviews sort before requests, each group by name
    assert!(
        out.contains("reviewers:\tCopilot (AI) (Commented), alice (Changes requested), ghost (Commented), carol (Requested), dave (Dave D) (Requested), org/core (Requested), robo (Requested)\n"),
        "{out}"
    );
    // a pending review that is also requested shows as requested
    let mut n = view_node();
    n["reviews"]["nodes"] = json!([review("bob", "PENDING")]);
    n["reviewRequests"]["nodes"] = json!([user_request("bob", "")]);
    assert!(view(&n).unwrap().contains("reviewers:\tbob (Requested)\n"));
}

#[test]
fn pr_view_text_hands_over_what_it_cannot_do_exactly() {
    let mut n = view_node();
    n["reviews"]["pageInfo"]["hasNextPage"] = json!(true);
    assert!(view(&n).is_err());
    let mut n = view_node();
    n["reviews"]["nodes"] = json!([review("x", "SOMETHING_NEW")]);
    assert!(view(&n).is_err());
    let mut n = view_node();
    n.as_object_mut().unwrap().remove("additions");
    assert!(view(&n).is_err());
}

#[test]
fn project_items_are_listed_with_their_status() {
    let mut n = view_node();
    n["projectItems"] = json!({ "nodes": [
        { "id": "1", "project": { "id": "P", "title": "Roadmap" }, "status": { "optionId": "o", "name": "Doing" } },
        null,
        { "id": "2", "project": { "id": "Q", "title": "Bugs" }, "status": null },
    ] });
    assert!(view(&n).unwrap().contains("projects:\tRoadmap (Doing), Bugs (No Status)\n"));
}

/// A transport with scripted answers by operation, to test the project-items handling without fixtures.
struct Scripted {
    main: Res<Value>,
    projects: Res<Value>,
}

impl Transport for Scripted {
    fn graphql(&self, query: &str, _vars: &Value) -> Res<Value> {
        if query.contains("ProjectItems") { self.projects.clone() } else { self.main.clone() }
    }
    fn rest(&self, _: &str, _: Option<&str>) -> Res<crate::compat::types::RestResp> { unreachable!() }
    fn rest_paged(&self, _: &str, _: usize) -> Res<Vec<Value>> { unreachable!() }
}

#[test]
fn project_items_query_failures() {
    let main = json!({ "repository": { "pullRequest": view_node() } });
    let projects = |n: Value| json!({ "repository": { "pullRequest": { "projectItems": n } } });
    let run_with = |projects: Res<Value>| run(&pr::VIEW, &argv("7 -R o/r"), &Scripted { main: Ok(main.clone()), projects });
    // a GraphQL error (the usual missing read:project scope) is ignored, like gh does
    assert!(run_with(Err(Fallback(Reason::Parse))).is_ok());
    // another kind of failure hands over to gh
    assert_eq!(run_with(Err(Fallback(Reason::Http(502)))).unwrap_err().0, Reason::Http(502));
    // items are shown
    let ok = run_with(Ok(projects(json!({ "totalCount": 1, "nodes": [{ "id": "1", "project": { "id": "P", "title": "Roadmap" }, "status": null }], "pageInfo": { "hasNextPage": false } })))).unwrap();
    assert!(ok.2.contains("projects:\tRoadmap (No Status)\n"));
    // more than one page of items needs gh's paging
    assert!(run_with(Ok(projects(json!({ "nodes": [], "pageInfo": { "hasNextPage": true, "endCursor": "c" } })))).is_err());
    // the main query failing is a fallback whatever the other says
    let failing = Scripted { main: Err(Fallback(Reason::Http(404))), projects: Ok(projects(json!({ "nodes": [] }))) };
    assert_eq!(run(&pr::VIEW, &argv("7 -R o/r"), &failing).unwrap_err().0, Reason::Http(404));
    // a missing PR (null node) is a fallback
    let none = Scripted { main: Ok(json!({ "repository": { "pullRequest": null } })), projects: Err(Fallback(Reason::Parse)) };
    assert!(run(&pr::VIEW, &argv("7 -R o/r"), &none).is_err());
}

fn issue_node() -> Value {
    json!({
        "__typename": "Issue", "number": 9, "title": "I", "state": "OPEN", "body": "text", "author": { "login": "me", "id": "U", "name": "Me" },
        "milestone": null, "assignees": { "nodes": [], "totalCount": 0 }, "labels": { "nodes": [], "totalCount": 0 },
        "comments": { "totalCount": 2 }, "issueType": null, "parent": null,
        "subIssues": { "nodes": [], "totalCount": 0 }, "subIssuesSummary": { "total": 0, "completed": 0, "percentCompleted": 0 },
        "blockedBy": { "nodes": [], "totalCount": 0 }, "blocking": { "nodes": [], "totalCount": 0 }, "id": "I_x", "projectItems": { "nodes": [] },
    })
}

fn issue_text(node: &Value) -> Res<String> {
    let s = snapshot(vec![("9", node.clone())]);
    issue::VIEW.render(&s, &served(&issue::VIEW, "9"), &FixedClock(0)).map(|o| o.stdout)
}

#[test]
fn issue_view_text_relations_and_empty_values() {
    assert_eq!(
        issue_text(&issue_node()).unwrap(),
        "title:\tI\nstate:\tOPEN\nauthor:\tme (Me)\nlabels:\t\ncomments:\t2\nassignees:\t\nprojects:\t\nmilestone:\t\nissue-type:\t\nparent:\t\nsub-issues:\t\nsub-issues-completed:\t\nblocked-by:\t\nblocking:\t\nnumber:\t9\n--\ntext\n"
    );
    let mut n = issue_node();
    let linked = |repo: &str, number: u64| json!({ "id": "x", "number": number, "title": "t", "url": "u", "state": "OPEN", "repository": { "nameWithOwner": repo } });
    n["issueType"] = json!({ "id": "T", "name": "Bug", "description": "", "color": "" });
    n["parent"] = linked("o/r", 1);
    n["subIssues"] = json!({ "nodes": [linked("o/r", 2), linked("o/other", 3)], "totalCount": 2 });
    n["subIssuesSummary"] = json!({ "total": 2, "completed": 1, "percentCompleted": 50.0 });
    n["blockedBy"] = json!({ "nodes": [linked("o/r", 4)], "totalCount": 1 });
    n["blocking"] = json!({ "nodes": [linked("o/r", 5), linked("o/r", 6)], "totalCount": 2 });
    n["labels"] = json!({ "nodes": [{ "name": "b" }, { "name": "A" }], "totalCount": 9 });
    n["assignees"] = json!({ "nodes": [{ "login": "x", "name": "X" }], "totalCount": 2 });
    n["milestone"] = json!({ "title": "M" });
    n["state"] = json!("CLOSED");
    let out = issue_text(&n).unwrap();
    for line in [
        "state:\tCLOSED\n", "labels:\tA, b\n", "assignees:\tx (X), …\n", "milestone:\tM\n", "issue-type:\tBug\n", "parent:\to/r#1\n",
        "sub-issues:\to/r#2, o/other#3\n", "sub-issues-completed:\t1/2\n", "blocked-by:\to/r#4\n", "blocking:\to/r#5, o/r#6\n",
    ] {
        assert!(out.contains(line), "{line:?} missing in {out}");
    }
    // a pull request behind the number is not an issue view
    let mut pr_node = issue_node();
    pr_node["__typename"] = json!("PullRequest");
    let data = json!({ "repository": { "hasIssuesEnabled": true, "issue": pr_node } });
    let t = Scripted { main: Ok(data), projects: Err(Fallback(Reason::Parse)) };
    assert!(run(&issue::VIEW, &argv("9 -R o/r"), &t).is_err());
    let off = json!({ "repository": { "hasIssuesEnabled": false, "issue": null } });
    let t = Scripted { main: Ok(off), projects: Err(Fallback(Reason::Parse)) };
    assert!(run(&issue::VIEW, &argv("9 -R o/r"), &t).is_err());
}

// ---------------------------------------------------------------------------------------------------------------
// Fetching

/// Answers every page of a list from a script and remembers the variables it was asked with.
struct Pages {
    pages: Mutex<Vec<Value>>,
    asked: Mutex<Vec<Value>>,
}

impl Transport for Pages {
    fn graphql(&self, _query: &str, vars: &Value) -> Res<Value> {
        self.asked.lock().unwrap().push(vars.clone());
        let mut pages = self.pages.lock().unwrap();
        if pages.is_empty() { Err(Fallback(Reason::Http(0))) } else { Ok(pages.remove(0)) }
    }
    fn rest(&self, _: &str, _: Option<&str>) -> Res<crate::compat::types::RestResp> { unreachable!() }
    fn rest_paged(&self, _: &str, _: usize) -> Res<Vec<Value>> { unreachable!() }
}

fn page(numbers: &[u64], next: Option<&str>) -> Value {
    let nodes: Vec<Value> = numbers.iter().map(|n| pr_item(*n, "t", "OPEN", false)).collect();
    json!({ "repository": { "pullRequests": { "totalCount": 999, "nodes": nodes, "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next } } } })
}

#[test]
fn paging_asks_like_gh_and_drops_duplicates() {
    let t = Pages {
        pages: Mutex::new(vec![page(&(1..=100).rev().collect::<Vec<_>>(), Some("c1")), page(&[100, 99, 201, 202, 203], Some("c2")), page(&[1000], None)]),
        asked: Mutex::new(Vec::new()),
    };
    let p = served(&pr::LIST, "-L 103 -R o/r");
    let snap = pr::LIST.fetch(&t, &FixedClock(7), &p, &Repo { owner: "o".into(), name: "r".into() }).unwrap();
    // 100 on page one, then 3 more: 100 and 99 are duplicates and the walk stops at 103 items
    assert_eq!(snap.items.len(), 103);
    assert_eq!(snap.fetched_ms, 7);
    assert_eq!(snap.items[100].0, Key("201".into()));
    let asked = t.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[0], json!({ "owner": "o", "repo": "r", "state": ["OPEN"], "limit": 100 }));
    assert_eq!(asked[1], json!({ "owner": "o", "repo": "r", "state": ["OPEN"], "limit": 3, "endCursor": "c1" }));
}

#[test]
fn paging_stops_when_there_is_no_next_page_and_rejects_odd_shapes() {
    let t = Pages { pages: Mutex::new(vec![page(&[3, 2, 1], None)]), asked: Mutex::new(Vec::new()) };
    let p = served(&pr::LIST, "-R o/r");
    let snap = pr::LIST.fetch(&t, &FixedClock(0), &p, &Repo { owner: "o".into(), name: "r".into() }).unwrap();
    assert_eq!(snap.items.len(), 3);
    assert_eq!(t.asked.lock().unwrap()[0]["limit"], 30);
    let t = Pages { pages: Mutex::new(vec![json!({ "repository": null })]), asked: Mutex::new(Vec::new()) };
    assert!(pr::LIST.fetch(&t, &FixedClock(0), &p, &Repo { owner: "o".into(), name: "r".into() }).is_err());
    let t = Pages { pages: Mutex::new(vec![json!({ "repository": { "pullRequests": { "nodes": [{ "number": 1 }], "pageInfo": { "hasNextPage": false } } } })]), asked: Mutex::new(Vec::new()) };
    assert!(pr::LIST.fetch(&t, &FixedClock(0), &p, &Repo { owner: "o".into(), name: "r".into() }).is_err());
}

#[test]
fn follow_adds_number_to_the_query_for_identity_but_not_to_the_rows() {
    let repo = Repo { owner: "o".into(), name: "r".into() };
    let follow = served(&pr::LIST, "--follow --json title");
    let t = Pages { pages: Mutex::new(vec![page(&[8, 7], None)]), asked: Mutex::new(Vec::new()) };
    let snap = pr::LIST.fetch(&t, &FixedClock(0), &follow, &repo).unwrap();
    assert_eq!(snap.items.iter().map(|(k, _)| k.0.as_str()).collect::<Vec<_>>(), ["8", "7"]);
    let Change::Upsert(_, row) = &pr::LIST.diff(&Snapshot::default(), &snap, &follow)[0] else { panic!() };
    assert_eq!(row.json, json!({ "title": "t" }));
    // a one-shot `--json title` asks for exactly what gh asks for, and its items are keyed by position
    let once = served(&pr::LIST, "--json title");
    let t = Pages { pages: Mutex::new(vec![page(&[8, 7], None)]), asked: Mutex::new(Vec::new()) };
    let snap = pr::LIST.fetch(&t, &FixedClock(0), &once, &repo).unwrap();
    assert_eq!(snap.items.iter().map(|(k, _)| k.0.as_str()).collect::<Vec<_>>(), ["0", "1"]);
    assert_eq!(pr::LIST.render(&snap, &once, &FixedClock(0)).unwrap().stdout, "[{\"title\":\"t\"},{\"title\":\"t\"}]\n");
}

#[test]
fn base_and_head_filters_become_variables() {
    let t = Pages { pages: Mutex::new(vec![page(&[1], None)]), asked: Mutex::new(Vec::new()) };
    let p = served(&pr::LIST, "-R o/r -B main -H feat/x");
    pr::LIST.fetch(&t, &FixedClock(0), &p, &Repo { owner: "o".into(), name: "r".into() }).unwrap();
    assert_eq!(t.asked.lock().unwrap()[0], json!({ "owner": "o", "repo": "r", "state": ["OPEN"], "limit": 30, "baseBranch": "main", "headBranch": "feat/x" }));
}

#[test]
fn issue_list_needs_issues_enabled() {
    let off = json!({ "repository": { "hasIssuesEnabled": false, "issues": { "nodes": [], "pageInfo": { "hasNextPage": false } } } });
    let t = Pages { pages: Mutex::new(vec![off]), asked: Mutex::new(Vec::new()) };
    let p = served(&issue::LIST, "--json number -R o/r");
    assert!(issue::LIST.fetch(&t, &FixedClock(0), &p, &Repo { owner: "o".into(), name: "r".into() }).is_err());
}

// ---------------------------------------------------------------------------------------------------------------
// GraphQL-to-gh conversion edge cases that the recorded data may not contain

#[test]
fn convert_handles_nulls_like_go_zero_values() {
    let node = json!({
        "number": 1, "stateReason": null, "body": null, "author": null, "mergedBy": null, "milestone": null,
        "headRepositoryOwner": null, "headRepository": null, "closedAt": null, "reviewDecision": null,
        "assignees": { "nodes": [{ "id": "A", "login": "a", "name": null, "databaseId": null }], "totalCount": 1 },
        "labels": { "nodes": [{ "id": "L", "name": "n", "description": null, "color": "fff" }], "totalCount": 1 },
    });
    let fields = ["number", "stateReason", "body", "author", "mergedBy", "milestone", "headRepositoryOwner", "headRepository", "closedAt", "reviewDecision", "assignees", "labels"];
    let v = pr::convert_node(&node, &fields).unwrap();
    assert_eq!(v["stateReason"], "");
    assert_eq!(v["body"], "");
    assert_eq!(v["reviewDecision"], "");
    assert_eq!(v["author"], json!({ "is_bot": true, "login": "app/" }));
    assert_eq!(v["mergedBy"], Value::Null);
    assert_eq!(v["headRepositoryOwner"], json!({ "id": "", "login": "", "name": "" }));
    assert_eq!(v["assignees"][0], json!({ "id": "A", "login": "a", "name": "", "databaseId": 0 }));
    assert_eq!(v["labels"][0]["description"], "");
    // a bot author has no id, a user has
    let bot = json!({ "author": { "login": "dependabot" } });
    assert_eq!(pr::convert_node(&bot, &["author"]).unwrap()["author"], json!({ "is_bot": true, "login": "app/dependabot" }));
    let user = json!({ "author": { "login": "me", "id": "U1", "name": null } });
    assert_eq!(pr::convert_node(&user, &["author"]).unwrap()["author"], json!({ "is_bot": false, "login": "me", "id": "U1", "name": "" }));
    // a field the node lacks, or one we do not know, is not guessed
    assert!(pr::convert_node(&json!({}), &["title"]).is_err());
    assert!(pr::convert_node(&node, &["comments"]).is_err());
}

#[test]
fn status_check_rollup_follows_gh_export() {
    let ctx = |nodes: Value, more: bool| json!({ "statusCheckRollup": { "nodes": [{ "commit": { "statusCheckRollup": { "contexts": { "nodes": nodes, "pageInfo": { "hasNextPage": more } } } } }] } });
    let run = json!({ "__typename": "CheckRun", "name": "build", "checkSuite": { "workflowRun": null }, "status": "IN_PROGRESS", "conclusion": null,
                      "startedAt": "2026-01-01T00:00:00Z", "completedAt": null, "detailsUrl": "https://x" });
    let status = json!({ "__typename": "StatusContext", "context": "ci", "state": "SUCCESS", "targetUrl": null, "createdAt": "2026-01-02T00:00:00Z", "description": "d" });
    let v = pr::convert_node(&ctx(json!([run, status]), false), &["statusCheckRollup"]).unwrap();
    assert_eq!(v["statusCheckRollup"][0], json!({ "__typename": "CheckRun", "name": "build", "workflowName": "", "status": "IN_PROGRESS", "conclusion": "",
                                                    "startedAt": "2026-01-01T00:00:00Z", "completedAt": "0001-01-01T00:00:00Z", "detailsUrl": "https://x" }));
    assert_eq!(v["statusCheckRollup"][1], json!({ "__typename": "StatusContext", "context": "ci", "state": "SUCCESS", "targetUrl": "", "startedAt": "2026-01-02T00:00:00Z" }));
    // no commit: null; a commit without checks: []; more than 100 checks need gh's paging
    assert_eq!(pr::convert_node(&json!({ "statusCheckRollup": { "nodes": [] } }), &["statusCheckRollup"]).unwrap()["statusCheckRollup"], Value::Null);
    let none = json!({ "statusCheckRollup": { "nodes": [{ "commit": { "statusCheckRollup": null } }] } });
    assert_eq!(pr::convert_node(&none, &["statusCheckRollup"]).unwrap()["statusCheckRollup"], json!([]));
    assert!(pr::convert_node(&ctx(json!([]), true), &["statusCheckRollup"]).is_err());
}

#[test]
fn review_requests_keep_users_and_teams_only() {
    let node = json!({ "reviewRequests": { "nodes": [
        user_request("u", "U"),
        json!({ "requestedReviewer": { "__typename": "Team", "name": "Core", "slug": "core", "organization": { "login": "org" } } }),
        json!({ "requestedReviewer": { "__typename": "Bot", "login": "b" } }),
    ] } });
    let v = pr::convert_node(&node, &["reviewRequests"]).unwrap();
    assert_eq!(v["reviewRequests"], json!([{ "__typename": "User", "login": "u" }, { "__typename": "Team", "name": "Core", "slug": "org/core" }]));
}

#[test]
fn actor_names() {
    use pr::actor_display_name as n;
    assert_eq!(n("", "me", "Me"), "me (Me)");
    assert_eq!(n("", "me", ""), "me");
    assert_eq!(n("Bot", "robo", "ignored"), "robo");
    for login in ["Copilot", "copilot-swe-agent", "copilot-pull-request-reviewer"] {
        assert_eq!(n("", login, ""), "Copilot (AI)");
    }
    assert_eq!(n("", "", ""), "");
}

#[test]
fn no_secret_shaped_strings_in_the_fixtures() {
    for group in ["pr", "issue"] {
        for e in std::fs::read_dir(fixtures(group)).unwrap() {
            let path = e.unwrap().path();
            let text = std::fs::read_to_string(&path).unwrap();
            // token prefixes followed by token-like characters (prose may mention the prefixes) and gh's masked header
            for prefix in ["ghp_", "gho_", "ghs_", "ghu_", "ghr_", "github_pat_"] {
                for (at, _) in text.match_indices(prefix) {
                    let rest = &text[at + prefix.len()..];
                    let run = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').count();
                    assert!(run < 20, "{} contains something shaped like a {prefix} token", path.display());
                }
            }
            assert!(!text.contains("token ████"), "{} contains a masked header", path.display());
        }
    }
}
