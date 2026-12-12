//! `pub static LIST`, `VIEW`: `issue list` (spec 4.2, 4.9) and `issue view` (spec 4.4).
//!
//! Lane D. Same shape as `pr.rs`, whose helpers do the paging, the GraphQL-to-gh conversion and the follow rows.
use super::pr::{
    actor_display_name, assignee_list, convert_node, fetch_with_projects, item_key, list_fields, list_rows, paged, parse_list, parse_view,
    project_list, render_list, sorted_label_names, vars, view_number, with_projects,
};
use crate::compat::args::{self, FlagSpec};
use crate::compat::types::{Change, Clock, Command, Fallback, Feature, Key, Out, Parsed, Reason, Repo, Res, Row, Snapshot, Transport, WakeSpec};
use crate::gh::queries;
use crate::live::diff::diff_rows;
use crate::render::json as rjson;
use crate::render::table;
use serde_json::{json, Map, Value};

const LIST_SPEC: &[FlagSpec] = &[args::REPO, super::pr::JSON, args::LIMIT, super::pr::STATE, super::pr::FOLLOW, super::pr::TIMEOUT, super::pr::COUNT];

fn parse_err() -> Fallback {
    Fallback(Reason::Parse)
}

fn strs(v: &[String]) -> Vec<&str> {
    v.iter().map(String::as_str).collect()
}

/// Hub kinds that change what an issue list shows: lifecycle events, `touch` (edits, assignments), and comments,
/// which move `updatedAt` (a column of the text output).
const ISSUE_KINDS: &[&str] = &["issue", "touch", "comment"];

fn issue_wake(ev: &Value, _p: &Parsed) -> bool {
    match ev.get("kind").and_then(Value::as_str) {
        Some("issue") => true,
        Some("touch") => matches!(ev.get("item").and_then(Value::as_str), Some("issue") | Some("comment")),
        Some("comment") => ev.get("on").and_then(Value::as_str) == Some("issue"),
        _ => false,
    }
}

// ---------------------------------------------------------------------------------------------------------------
// issue list

/// `gh issue list`: one GraphQL call, tab text or `--json`, plus `--follow`.
pub struct IssueList;

/// The `issue list` command, registered in `compat/registry.rs`.
pub static LIST: IssueList = IssueList;

impl Command for IssueList {
    fn feature(&self, p: &Parsed) -> Feature {
        if p.json.is_some() { Feature::IssueListJson } else { Feature::IssueListText }
    }

    fn parse(&self, argv: &[String]) -> Res<Parsed> {
        parse_list(LIST_SPEC, argv, rjson::ISSUE_LIST_FIELDS)
    }

    fn fetch(&self, t: &dyn Transport, c: &dyn Clock, p: &Parsed, repo: &Repo) -> Res<Snapshot> {
        let fields = list_fields(p, queries::ISSUE_LIST_TEXT_FIELDS);
        let mut variables = Map::new();
        variables.insert("owner".into(), json!(repo.owner));
        variables.insert("repo".into(), json!(repo.name));
        variables.insert("states".into(), json!(["OPEN"]));
        let nodes = paged(t, &queries::issue_list(&fields), variables, p.limit.unwrap_or(30), false, &|data| {
            let repository = data.get("repository").ok_or_else(parse_err)?;
            // gh stops with "the repository has disabled issues"; gh can say that itself
            if repository.get("hasIssuesEnabled").and_then(Value::as_bool) != Some(true) {
                return Err(parse_err());
            }
            repository.get("issues").cloned().ok_or_else(parse_err)
        })?;
        let wanted = strs(&fields);
        let mut items = Vec::with_capacity(nodes.len());
        for (i, node) in nodes.iter().enumerate() {
            let item = convert_node(node, &wanted)?;
            items.push((item_key(&item, i), item));
        }
        Ok(Snapshot { items, fetched_ms: c.now_ms() })
    }

    fn render(&self, s: &Snapshot, p: &Parsed, _c: &dyn Clock) -> Res<Out> {
        render_list(s, p, table::issue_list_row)
    }

    fn wake(&self, _p: &Parsed, _repo: &Repo) -> Option<WakeSpec> {
        Some(WakeSpec { kinds: ISSUE_KINDS, predicate: issue_wake, safety_poll_secs: 60 })
    }

    fn diff(&self, prev: &Snapshot, next: &Snapshot, p: &Parsed) -> Vec<Change> {
        diff_rows(&list_rows(prev, p, table::issue_list_row), &list_rows(next, p, table::issue_list_row))
    }

    fn is_pending(&self, _s: &Snapshot) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------------------------------------------
// issue view

/// `gh issue view <number|url>`: one GraphQL call.
pub struct IssueView;

/// The `issue view` command, registered in `compat/registry.rs`.
pub static VIEW: IssueView = IssueView;

impl Command for IssueView {
    fn feature(&self, p: &Parsed) -> Feature {
        if p.json.is_some() { Feature::IssueViewJson } else { Feature::IssueViewText }
    }

    fn parse(&self, argv: &[String]) -> Res<Parsed> {
        parse_view(argv, rjson::ISSUE_VIEW_FIELDS)
    }

    fn fetch(&self, t: &dyn Transport, c: &dyn Clock, p: &Parsed, repo: &Repo) -> Res<Snapshot> {
        let number = view_number(p)?;
        let variables = vars(&[("owner", json!(repo.owner)), ("repo", json!(repo.name)), ("number", json!(number))]);
        // the node must be an issue (a pull request number is another command's output in gh) in a repository
        // that has issues; gh words the other cases itself
        let locate = |data: &Value| -> Res<Value> {
            let repository = data.get("repository").ok_or_else(parse_err)?;
            if repository.get("hasIssuesEnabled").and_then(Value::as_bool) != Some(true) {
                return Err(parse_err());
            }
            let node = repository.get("issue").ok_or_else(parse_err)?;
            if node.get("__typename").and_then(Value::as_str) != Some("Issue") {
                return Err(parse_err());
            }
            Ok(node.clone())
        };
        let item = match &p.json {
            Some(fields) => {
                let data = t.graphql(&queries::issue_view(fields), &variables)?;
                convert_node(&locate(&data)?, &strs(fields))?
            }
            None => {
                let (node, projects) =
                    fetch_with_projects(t, &queries::issue_view_text(), &variables, &queries::issue_project_items(), &locate, repo, number)?;
                with_projects(node, projects)?
            }
        };
        Ok(Snapshot { items: vec![(Key(number.to_string()), item)], fetched_ms: c.now_ms() })
    }

    fn render(&self, s: &Snapshot, p: &Parsed, _c: &dyn Clock) -> Res<Out> {
        let (_, item) = s.items.first().ok_or_else(parse_err)?;
        let stdout = match &p.json {
            Some(fields) => rjson::to_gh_string(&rjson::project(item, fields)),
            None => view_text(item)?,
        };
        Ok(Out { stdout, stderr: String::new(), code: 0 })
    }

    fn wake(&self, _p: &Parsed, _repo: &Repo) -> Option<WakeSpec> {
        None
    }

    fn diff(&self, prev: &Snapshot, next: &Snapshot, p: &Parsed) -> Vec<Change> {
        let fields = p.json.clone().unwrap_or_default();
        let rows = |s: &Snapshot| -> Vec<(Key, Row)> {
            s.items.iter().map(|(k, v)| (k.clone(), Row { text: String::new(), json: rjson::canonical(&rjson::project(v, &fields)) })).collect()
        };
        diff_rows(&rows(prev), &rows(next))
    }

    fn is_pending(&self, _s: &Snapshot) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Text of `issue view` in a pipe

fn text(node: &Value, key: &str) -> Res<String> {
    match node.get(key).ok_or_else(parse_err)? {
        Value::Null => Ok(String::new()),
        Value::String(s) => Ok(s.clone()),
        _ => Err(parse_err()),
    }
}

/// A string that may be absent or null (an `...on User{name}` field), as `""`.
fn loose(node: &Value, key: &str) -> String {
    node.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

/// `owner/repo#N` of a linked issue.
fn linked_ref(issue: &Value) -> Res<String> {
    let repo = issue.get("repository").and_then(|r| r.get("nameWithOwner")).and_then(Value::as_str).ok_or_else(parse_err)?;
    let number = issue.get("number").and_then(Value::as_u64).ok_or_else(parse_err)?;
    Ok(format!("{repo}#{number}"))
}

fn linked_refs(node: &Value, key: &str) -> Res<String> {
    let nodes = node.get(key).and_then(|c| c.get("nodes")).and_then(Value::as_array).ok_or_else(parse_err)?;
    Ok(nodes.iter().map(linked_ref).collect::<Res<Vec<_>>>()?.join(", "))
}

/// gh's `printRawIssuePreview`.
fn view_text(node: &Value) -> Res<String> {
    let author = match node.get("author").ok_or_else(parse_err)? {
        Value::Null => String::new(),
        a => actor_display_name("", &loose(a, "login"), &loose(a, "name")),
    };
    let milestone = match node.get("milestone").ok_or_else(parse_err)? {
        Value::Null => String::new(),
        m => text(m, "title")?,
    };
    let issue_type = match node.get("issueType").ok_or_else(parse_err)? {
        Value::Null => String::new(),
        t => text(t, "name")?,
    };
    let parent = match node.get("parent").ok_or_else(parse_err)? {
        Value::Null => String::new(),
        p => linked_ref(p)?,
    };
    let summary = node.get("subIssuesSummary").ok_or_else(parse_err)?;
    let total = summary.get("total").and_then(Value::as_u64).unwrap_or(0);
    let completed = if total > 0 { format!("{}/{total}", summary.get("completed").and_then(Value::as_u64).unwrap_or(0)) } else { String::new() };
    let comments = node.get("comments").and_then(|c| c.get("totalCount")).and_then(Value::as_u64).ok_or_else(parse_err)?;
    let number = node.get("number").and_then(Value::as_u64).ok_or_else(parse_err)?;
    let mut out = String::new();
    out.push_str(&format!("title:\t{}\n", text(node, "title")?));
    out.push_str(&format!("state:\t{}\n", text(node, "state")?));
    out.push_str(&format!("author:\t{author}\n"));
    out.push_str(&format!("labels:\t{}\n", sorted_label_names(node)?.join(", ")));
    out.push_str(&format!("comments:\t{comments}\n"));
    out.push_str(&format!("assignees:\t{}\n", assignee_list(node)?));
    out.push_str(&format!("projects:\t{}\n", project_list(node)?));
    out.push_str(&format!("milestone:\t{milestone}\n"));
    out.push_str(&format!("issue-type:\t{issue_type}\n"));
    out.push_str(&format!("parent:\t{parent}\n"));
    out.push_str(&format!("sub-issues:\t{}\n", linked_refs(node, "subIssues")?));
    out.push_str(&format!("sub-issues-completed:\t{completed}\n"));
    out.push_str(&format!("blocked-by:\t{}\n", linked_refs(node, "blockedBy")?));
    out.push_str(&format!("blocking:\t{}\n", linked_refs(node, "blocking")?));
    out.push_str(&format!("number:\t{number}\n"));
    out.push_str("--\n");
    out.push_str(&text(node, "body")?);
    out.push('\n');
    Ok(out)
}
