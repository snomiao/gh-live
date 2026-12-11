//! `pub static LIST`, `VIEW`: `pr list` (spec 4.1, 4.9) and `pr view` (spec 4.3).
//!
//! Lane D. One GraphQL call each (`pr view` text adds the project-items query gh makes, in parallel). The helpers
//! at the top (`parse_list`, `paged`, `convert`, `actor_display_name`, `list_rows`) are shared with `issue.rs`.
//!
//! Snapshot items are the gh-shaped JSON of the fetched fields: for `--json` exactly the requested fields (what
//! gh's `ExportData` would hold), for text the fields of the text output. For the `pr view` text the item is the
//! raw GraphQL node plus a `projectItems` connection, which `view_text` prints.
use crate::compat::args::{self, FlagSpec};
use crate::compat::types::{
    Change, Clock, Command, Fallback, Feature, Key, Out, Parsed, Raw, Reason, Repo, Res, Row, Snapshot, Transport, WakeSpec,
};
use crate::gh::queries;
use crate::live::diff::diff_rows;
use crate::render::json as rjson;
use crate::render::table;
use serde_json::{json, Map, Value};

// ---------------------------------------------------------------------------------------------------------------
// Flags

const fn value_flag(long: &'static str, short: Option<char>) -> FlagSpec {
    FlagSpec { long, short, takes_value: true, repeatable: false }
}

const fn switch(long: &'static str) -> FlagSpec {
    FlagSpec { long, short: None, takes_value: false, repeatable: false }
}

/// `--json` as a repeatable flag: gh accumulates `--json a --json b`, which we hand to gh instead of guessing.
pub(crate) const JSON: FlagSpec = FlagSpec { long: "json", short: None, takes_value: true, repeatable: true };
pub(crate) const STATE: FlagSpec = value_flag("state", Some('s'));
const BASE: FlagSpec = value_flag("base", Some('B'));
const HEAD: FlagSpec = value_flag("head", Some('H'));
pub(crate) const FOLLOW: FlagSpec = switch("follow");
pub(crate) const TIMEOUT: FlagSpec = value_flag("timeout", None);
pub(crate) const COUNT: FlagSpec = value_flag("count", None);

const LIST_SPEC: &[FlagSpec] = &[args::REPO, JSON, args::LIMIT, STATE, BASE, HEAD, FOLLOW, TIMEOUT, COUNT];
const VIEW_SPEC: &[FlagSpec] = &[args::REPO, JSON];

fn flag(name: &str) -> Fallback {
    Fallback(Reason::Flag(name.to_string()))
}

fn parse_err() -> Fallback {
    Fallback(Reason::Parse)
}

/// Parse a list command's argv (strict table), and check what the command serves: no positional arguments,
/// `--state open` only, a positive `--limit`, `--json` fields from `allowed` given once, and `--timeout` and
/// `--count` only next to `--follow`.
pub(crate) fn parse_list(spec: &[FlagSpec], argv: &[String], allowed: &[&str]) -> Res<Parsed> {
    let raw = args::parse(spec, argv)?;
    if !raw.positionals.is_empty() {
        return Err(flag("<arg>"));
    }
    if raw.value("state").is_some_and(|s| s != "open") {
        return Err(flag("--state"));
    }
    if raw.all("json").len() > 1 {
        return Err(flag("--json"));
    }
    if !raw.has("follow") && (raw.value("timeout").is_some() || raw.value("count").is_some()) {
        return Err(flag("--timeout"));
    }
    finish(raw, allowed)
}

/// The checks shared by the list and view commands once the flag table has been applied.
fn finish(raw: Raw, allowed: &[&str]) -> Res<Parsed> {
    if raw.all("json").len() > 1 {
        return Err(flag("--json"));
    }
    let p = Parsed::from_raw(raw)?;
    if p.limit == Some(0) {
        return Err(flag("--limit"));
    }
    if let Some(fields) = &p.json {
        rjson::validate_fields(fields, allowed)?;
    }
    Ok(p)
}

/// Parse `pr view` / `issue view`: exactly one argument, `-R` and `--json`. The argument is a number or a URL
/// (the dispatcher replaces a URL by its number once it has checked it and taken the repo from it); a branch name
/// or `#12` is gh's.
pub(crate) fn parse_view(argv: &[String], allowed: &[&str]) -> Res<Parsed> {
    let raw = args::parse(VIEW_SPEC, argv)?;
    if raw.positionals.len() != 1 || !(is_number(&raw.positionals[0]) || raw.positionals[0].contains("://")) {
        return Err(flag("<id>"));
    }
    finish(raw, allowed)
}

fn is_number(s: &str) -> bool {
    !s.is_empty() && s.len() <= 9 && s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u64>().is_ok_and(|n| n > 0)
}

/// The PR or issue number of a view command (checked by `parse_view`).
pub(crate) fn view_number(p: &Parsed) -> Res<u64> {
    p.id().and_then(|s| s.parse().ok()).ok_or_else(parse_err)
}

fn json_fields(p: &Parsed) -> Vec<String> {
    p.json.clone().unwrap_or_default()
}

fn strs(v: &[String]) -> Vec<&str> {
    v.iter().map(String::as_str).collect()
}

// ---------------------------------------------------------------------------------------------------------------
// GraphQL helpers

pub(crate) fn vars(pairs: &[(&str, Value)]) -> Value {
    Value::Object(pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect::<Map<_, _>>())
}

fn at<'a>(v: &'a Value, path: &[&str]) -> Res<&'a Value> {
    let mut cur = v;
    for key in path {
        cur = cur.get(*key).ok_or_else(parse_err)?;
    }
    Ok(cur)
}

/// Fetch a connection page by page like gh's lister: `limit` is asked as `min(limit, 100)` and then as
/// `min(page limit, rest)`, nodes are deduplicated by `number` when `dedupe` is set, and the walk stops at `limit`
/// nodes or the last page. `locate` finds the connection (`nodes`, `pageInfo`) in `data`.
pub(crate) fn paged(
    t: &dyn Transport,
    query: &str,
    mut variables: Map<String, Value>,
    limit: usize,
    dedupe: bool,
    locate: &dyn Fn(&Value) -> Res<Value>,
) -> Res<Vec<Value>> {
    let mut page_limit = limit.min(100);
    let mut out: Vec<Value> = Vec::new();
    let mut seen: Vec<u64> = Vec::new();
    loop {
        variables.insert("limit".to_string(), json!(page_limit));
        let data = t.graphql(query, &Value::Object(variables.clone()))?;
        let conn = locate(&data)?;
        let nodes = conn.get("nodes").and_then(Value::as_array).ok_or_else(parse_err)?;
        for node in nodes {
            if dedupe {
                let number = node.get("number").and_then(Value::as_u64).unwrap_or(0);
                if number > 0 && seen.contains(&number) {
                    continue;
                }
                seen.push(number);
            }
            out.push(node.clone());
            if out.len() == limit {
                return Ok(out);
            }
        }
        let page = conn.get("pageInfo").ok_or_else(parse_err)?;
        if page.get("hasNextPage").and_then(Value::as_bool) != Some(true) {
            return Ok(out);
        }
        let cursor = page.get("endCursor").and_then(Value::as_str).ok_or_else(parse_err)?;
        variables.insert("endCursor".to_string(), json!(cursor));
        page_limit = page_limit.min(limit - out.len());
    }
}

// ---------------------------------------------------------------------------------------------------------------
// GraphQL node to gh's JSON (Go's zero values: a null string is "", a null number 0)

fn field<'a>(node: &'a Value, key: &str) -> Res<&'a Value> {
    node.get(key).ok_or_else(parse_err)
}

/// A string that Go decodes into a `string`: null becomes `""`.
fn text(node: &Value, key: &str) -> Res<String> {
    match field(node, key)? {
        Value::Null => Ok(String::new()),
        Value::String(s) => Ok(s.clone()),
        _ => Err(parse_err()),
    }
}

/// A string that may be absent or null (an `...on User{name}` field), as `""`.
fn loose_text(node: &Value, key: &str) -> Res<String> {
    match node.get(key) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => Ok(s.clone()),
        _ => Err(parse_err()),
    }
}

fn int(node: &Value, key: &str) -> Res<Value> {
    match field(node, key)? {
        Value::Null => Ok(json!(0)),
        v if v.is_i64() || v.is_u64() => Ok(v.clone()),
        _ => Err(parse_err()),
    }
}

fn boolean(node: &Value, key: &str) -> Res<Value> {
    field(node, key)?.as_bool().map(Value::Bool).ok_or_else(parse_err)
}

/// A Go `*time.Time`: null stays null.
fn opt_time(node: &Value, key: &str) -> Res<Value> {
    match field(node, key)? {
        Value::Null => Ok(Value::Null),
        Value::String(s) => Ok(Value::String(s.clone())),
        _ => Err(parse_err()),
    }
}

fn nodes_of<'a>(node: &'a Value, key: &str) -> Res<&'a Vec<Value>> {
    field(node, key)?.get("nodes").and_then(Value::as_array).ok_or_else(parse_err)
}

/// gh's `Author`: a bot has no `id` (the `...on User` selection does not apply), a user has one.
fn author(v: &Value, null_is_ghost: bool) -> Res<Value> {
    if v.is_null() {
        return Ok(if null_is_ghost { json!({ "is_bot": true, "login": "app/" }) } else { Value::Null });
    }
    let login = loose_text(v, "login")?;
    let id = loose_text(v, "id")?;
    if id.is_empty() {
        return Ok(json!({ "is_bot": true, "login": format!("app/{login}") }));
    }
    Ok(json!({ "is_bot": false, "login": login, "id": id, "name": loose_text(v, "name")? }))
}

/// One requested field of a PR or issue node, in the form gh prints it with `--json`.
pub(crate) fn convert_field(name: &str, node: &Value) -> Res<Value> {
    Ok(match name {
        "number" | "additions" | "deletions" | "changedFiles" => int(node, name)?,
        "title" | "state" | "headRefName" | "baseRefName" | "headRefOid" | "baseRefOid" | "url" | "id" | "body"
        | "reviewDecision" | "mergeable" | "mergeStateStatus" | "stateReason" | "createdAt" | "updatedAt" => {
            Value::String(text(node, name)?)
        }
        "isDraft" | "closed" | "isCrossRepository" => boolean(node, name)?,
        "closedAt" | "mergedAt" => opt_time(node, name)?,
        "author" => author(field(node, name)?, true)?,
        "mergedBy" => author(field(node, name)?, false)?,
        "labels" => Value::Array(
            nodes_of(node, name)?
                .iter()
                .map(|l| Ok(json!({ "id": text(l, "id")?, "name": text(l, "name")?, "description": text(l, "description")?, "color": text(l, "color")? })))
                .collect::<Res<Vec<_>>>()?,
        ),
        "assignees" => Value::Array(
            nodes_of(node, name)?
                .iter()
                .map(|a| Ok(json!({ "id": text(a, "id")?, "login": text(a, "login")?, "name": text(a, "name")?, "databaseId": int(a, "databaseId")? })))
                .collect::<Res<Vec<_>>>()?,
        ),
        "milestone" => match field(node, name)? {
            Value::Null => Value::Null,
            m => json!({
                "number": int(m, "number")?, "title": text(m, "title")?, "description": text(m, "description")?,
                "dueOn": opt_time(m, "dueOn")?,
            }),
        },
        "headRepositoryOwner" => match field(node, name)? {
            // a deleted fork: gh decodes null into an empty `Owner`
            Value::Null => json!({ "id": "", "login": "", "name": "" }),
            o => json!({ "id": loose_text(o, "id")?, "login": loose_text(o, "login")?, "name": loose_text(o, "name")? }),
        },
        "headRepository" => match field(node, name)? {
            Value::Null => Value::Null,
            r => json!({ "id": text(r, "id")?, "name": text(r, "name")?, "nameWithOwner": text(r, "nameWithOwner")? }),
        },
        "latestReviews" => Value::Array(
            nodes_of(node, name)?
                .iter()
                .map(|r| {
                    let login = match field(r, "author")? {
                        Value::Null => String::new(),
                        a => loose_text(a, "login")?,
                    };
                    Ok(json!({
                        "id": "", "author": { "login": login }, "authorAssociation": text(r, "authorAssociation")?,
                        "body": text(r, "body")?, "submittedAt": opt_time(r, "submittedAt")?,
                        "includesCreatedEdit": false, "reactionGroups": [], "state": text(r, "state")?,
                        "commit": { "oid": "" },
                    }))
                })
                .collect::<Res<Vec<_>>>()?,
        ),
        "reviewRequests" => {
            // gh keeps users and teams and drops everything else (bots)
            let mut out = Vec::new();
            for req in nodes_of(node, name)? {
                let reviewer = field(req, "requestedReviewer")?;
                match reviewer.get("__typename").and_then(Value::as_str) {
                    Some("User") => out.push(json!({ "__typename": "User", "login": text(reviewer, "login")? })),
                    Some("Team") => {
                        let org = reviewer.get("organization").map(|o| loose_text(o, "login")).transpose()?.unwrap_or_default();
                        out.push(json!({
                            "__typename": "Team", "name": text(reviewer, "name")?,
                            "slug": format!("{org}/{}", text(reviewer, "slug")?),
                        }));
                    }
                    _ => {}
                }
            }
            Value::Array(out)
        }
        "statusCheckRollup" => status_check_rollup(field(node, name)?)?,
        _ => return Err(parse_err()),
    })
}

/// gh's `statusCheckRollup` export: the head commit's contexts as flat maps. No commit at all is `null`; a commit
/// without checks is `[]`. More than 100 contexts need gh's extra pages, so that is a fallback.
fn status_check_rollup(v: &Value) -> Res<Value> {
    let commits = v.get("nodes").and_then(Value::as_array).ok_or_else(parse_err)?;
    let Some(first) = commits.first() else { return Ok(Value::Null) };
    let rollup = field(field(first, "commit")?, "statusCheckRollup")?;
    if rollup.is_null() {
        return Ok(json!([]));
    }
    let contexts = field(rollup, "contexts")?;
    if contexts.get("pageInfo").and_then(|p| p.get("hasNextPage")).and_then(Value::as_bool) == Some(true) {
        return Err(parse_err());
    }
    const ZERO: &str = "0001-01-01T00:00:00Z";
    let time = |c: &Value, key: &str| -> Res<Value> {
        Ok(match field(c, key)? {
            Value::Null => json!(ZERO),
            Value::String(s) => json!(s),
            _ => return Err(parse_err()),
        })
    };
    let mut out = Vec::new();
    for c in contexts.get("nodes").and_then(Value::as_array).ok_or_else(parse_err)? {
        let typename = text(c, "__typename")?;
        out.push(if typename == "CheckRun" {
            let workflow = c
                .get("checkSuite")
                .and_then(|s| s.get("workflowRun"))
                .and_then(|w| w.get("workflow"))
                .and_then(|w| w.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            json!({
                "__typename": typename, "name": text(c, "name")?, "workflowName": workflow, "status": text(c, "status")?,
                "conclusion": text(c, "conclusion")?, "startedAt": time(c, "startedAt")?,
                "completedAt": time(c, "completedAt")?, "detailsUrl": text(c, "detailsUrl")?,
            })
        } else {
            json!({
                "__typename": typename, "context": text(c, "context")?, "state": text(c, "state")?,
                "targetUrl": text(c, "targetUrl")?, "startedAt": time(c, "createdAt")?,
            })
        });
    }
    Ok(Value::Array(out))
}

/// A whole node as gh's `ExportData(fields)` would hold it.
pub(crate) fn convert_node(node: &Value, fields: &[&str]) -> Res<Value> {
    let mut out = Map::new();
    for f in fields {
        out.insert((*f).to_string(), convert_field(f, node)?);
    }
    Ok(Value::Object(out))
}

/// The fields a list fetch asks for: `--json`'s own (or the text columns), plus `number` when following, because
/// the follow diff needs the identity of each item.
pub(crate) fn list_fields(p: &Parsed, text_fields: &[&str]) -> Vec<String> {
    let mut fields: Vec<String> = match &p.json {
        Some(f) => f.clone(),
        None => text_fields.iter().map(|s| s.to_string()).collect(),
    };
    if p.follow.is_some() && !fields.iter().any(|f| f == "number") {
        fields.push("number".to_string());
    }
    fields
}

/// The key of a fetched list item: its number, or its position when `number` was not asked for (a one-shot
/// `--json title`, where nothing compares items).
pub(crate) fn item_key(item: &Value, position: usize) -> Key {
    Key(item.get("number").and_then(Value::as_u64).map_or_else(|| position.to_string(), |n| n.to_string()))
}

// ---------------------------------------------------------------------------------------------------------------
// Lists: rendering, follow rows

/// The follow rows of a list snapshot: text rows in text mode, canonical JSON in `--json` mode.
pub(crate) fn list_rows(s: &Snapshot, p: &Parsed, text_row: fn(&Value) -> Option<String>) -> Vec<(Key, Row)> {
    let fields = json_fields(p);
    s.items
        .iter()
        .map(|(k, item)| {
            let row = if p.json.is_some() {
                Row { text: String::new(), json: rjson::canonical(&rjson::project(item, &fields)) }
            } else {
                Row { text: text_row(item).unwrap_or_default(), json: Value::Null }
            };
            (k.clone(), row)
        })
        .collect()
}

/// The stdout of a list: JSON array in gh's shape, or one tab row per item. An empty text list is `Empty`: gh
/// prints its own "no results" message.
pub(crate) fn render_list(s: &Snapshot, p: &Parsed, text_row: fn(&Value) -> Option<String>) -> Res<Out> {
    let stdout = if p.json.is_some() {
        let items: Vec<Value> = s.items.iter().map(|(_, v)| v.clone()).collect();
        rjson::to_gh_string(&rjson::project(&Value::Array(items), &json_fields(p)))
    } else {
        if s.items.is_empty() {
            return Err(Fallback(Reason::Empty));
        }
        let mut out = String::new();
        for (_, item) in &s.items {
            out.push_str(&text_row(item).ok_or_else(parse_err)?);
            out.push('\n');
        }
        out
    };
    Ok(Out { stdout, stderr: String::new(), code: 0 })
}

// ---------------------------------------------------------------------------------------------------------------
// Wake predicates (spec 2.3, 4.1)

/// Hub kinds that can change a PR list: lifecycle events, and `touch` for edits, assignments and the like.
const PR_KINDS: &[&str] = &["pr", "touch"];
/// With `updatedAt` requested, anything that bumps a PR's update time matters too.
const PR_KINDS_UPDATED: &[&str] = &["pr", "touch", "comment", "review", "check", "push"];

fn wants_updated_at(p: &Parsed) -> bool {
    p.json.as_ref().is_some_and(|f| f.iter().any(|f| f == "updatedAt"))
}

fn pr_wake(ev: &Value, p: &Parsed) -> bool {
    match ev.get("kind").and_then(Value::as_str) {
        Some("pr") => true,
        Some("touch") => ev.get("item").and_then(Value::as_str) == Some("pr") || (wants_updated_at(p) && ev.get("item").is_some()),
        Some("comment") => wants_updated_at(p) && ev.get("on").and_then(Value::as_str) == Some("pr"),
        Some("review") | Some("check") | Some("push") => wants_updated_at(p),
        _ => false,
    }
}

// ---------------------------------------------------------------------------------------------------------------
// pr list

/// `gh pr list`: one GraphQL call, tab text or `--json`, plus `--follow`.
pub struct PrList;

/// The `pr list` command, registered in `compat/registry.rs`.
pub static LIST: PrList = PrList;

impl Command for PrList {
    fn feature(&self, p: &Parsed) -> Feature {
        if p.json.is_some() { Feature::PrListJson } else { Feature::PrListText }
    }

    fn parse(&self, argv: &[String]) -> Res<Parsed> {
        let p = parse_list(LIST_SPEC, argv, rjson::PR_LIST_FIELDS)?;
        // `--head owner:branch` is a different lookup in gh
        if p.raw.value("head").is_some_and(|h| h.contains(':')) {
            return Err(flag("--head"));
        }
        Ok(p)
    }

    fn fetch(&self, t: &dyn Transport, c: &dyn Clock, p: &Parsed, repo: &Repo) -> Res<Snapshot> {
        let fields = list_fields(p, queries::PR_LIST_TEXT_FIELDS);
        let mut variables = Map::new();
        variables.insert("owner".into(), json!(repo.owner));
        variables.insert("repo".into(), json!(repo.name));
        variables.insert("state".into(), json!(["OPEN"]));
        for (long, var) in [("base", "baseBranch"), ("head", "headBranch")] {
            if let Some(v) = p.raw.value(long).filter(|v| !v.is_empty()) {
                variables.insert(var.into(), json!(v));
            }
        }
        let nodes = paged(t, &queries::pr_list(&fields), variables, p.limit.unwrap_or(30), true, &|data| {
            Ok(at(data, &["repository", "pullRequests"])?.clone())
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
        render_list(s, p, table::pr_list_row)
    }

    fn wake(&self, p: &Parsed, _repo: &Repo) -> Option<WakeSpec> {
        let kinds = if wants_updated_at(p) { PR_KINDS_UPDATED } else { PR_KINDS };
        Some(WakeSpec { kinds, predicate: pr_wake, safety_poll_secs: 60 })
    }

    fn diff(&self, prev: &Snapshot, next: &Snapshot, p: &Parsed) -> Vec<Change> {
        diff_rows(&list_rows(prev, p, table::pr_list_row), &list_rows(next, p, table::pr_list_row))
    }

    fn is_pending(&self, _s: &Snapshot) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------------------------------------------
// pr view

/// `gh pr view <number|url>`: one GraphQL call.
pub struct PrView;

/// The `pr view` command, registered in `compat/registry.rs`.
pub static VIEW: PrView = PrView;

impl Command for PrView {
    fn feature(&self, p: &Parsed) -> Feature {
        if p.json.is_some() { Feature::PrViewJson } else { Feature::PrViewText }
    }

    fn parse(&self, argv: &[String]) -> Res<Parsed> {
        parse_view(argv, rjson::PR_VIEW_FIELDS)
    }

    fn fetch(&self, t: &dyn Transport, c: &dyn Clock, p: &Parsed, repo: &Repo) -> Res<Snapshot> {
        let number = view_number(p)?;
        let variables = vars(&[("owner", json!(repo.owner)), ("repo", json!(repo.name)), ("pr_number", json!(number))]);
        let item = match &p.json {
            Some(fields) => {
                let data = t.graphql(&queries::pr_view(fields), &variables)?;
                let node = at(&data, &["repository", "pullRequest"])?;
                if node.is_null() {
                    return Err(parse_err());
                }
                convert_node(node, &strs(fields))?
            }
            None => {
                let (node, projects) = fetch_with_projects(
                    t,
                    &queries::pr_view_text(),
                    &variables,
                    &queries::pr_project_items(),
                    &|data| Ok(at(data, &["repository", "pullRequest"])?.clone()),
                    repo,
                    number,
                )?;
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
        let rows = |s: &Snapshot| -> Vec<(Key, Row)> {
            s.items
                .iter()
                .map(|(k, v)| (k.clone(), Row { text: String::new(), json: rjson::canonical(&rjson::project(v, &json_fields(p))) }))
                .collect()
        };
        diff_rows(&rows(prev), &rows(next))
    }

    fn is_pending(&self, s: &Snapshot) -> bool {
        s.items.iter().any(|(_, v)| v.get("mergeable").and_then(Value::as_str) == Some("UNKNOWN") && v.get("state").and_then(Value::as_str) == Some("OPEN"))
    }
}

/// Run the view query and gh's separate project-items query in parallel. A failure of the second one that is a
/// GraphQL error (no `read:project` scope, which gh ignores) means no project items; any other failure is a
/// fallback. Returns the node and the project items connection.
pub(crate) fn fetch_with_projects(
    t: &dyn Transport,
    query: &str,
    variables: &Value,
    projects_query: &str,
    locate: &dyn Fn(&Value) -> Res<Value>,
    repo: &Repo,
    number: u64,
) -> Res<(Value, Value)> {
    let project_vars = vars(&[
        ("endCursor", Value::Null),
        ("name", json!(repo.name)),
        ("number", json!(number)),
        ("owner", json!(repo.owner)),
    ]);
    let (main, projects) = std::thread::scope(|scope| {
        let second = scope.spawn(|| t.graphql(projects_query, &project_vars));
        let main = t.graphql(query, variables);
        // a panic in the other request is a bug, not "no project items": let it reach the dispatcher (gh takes over)
        (main, second.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
    });
    let node = locate(&main?)?;
    if node.is_null() {
        return Err(parse_err());
    }
    let items = match projects {
        Ok(data) => {
            let conn = data
                .get("repository")
                .and_then(|r| r.get("pullRequest").or_else(|| r.get("issue")))
                .and_then(|n| n.get("projectItems"))
                .cloned()
                .ok_or_else(parse_err)?;
            if conn.get("pageInfo").and_then(|p| p.get("hasNextPage")).and_then(Value::as_bool) == Some(true) {
                return Err(parse_err());
            }
            conn
        }
        Err(Fallback(Reason::Parse)) => json!({ "nodes": [] }),
        Err(other) => return Err(other),
    };
    Ok((node, items))
}

/// Put the project items connection into the node (as the `projectItems` field gh's finder fills in).
pub(crate) fn with_projects(mut node: Value, projects: Value) -> Res<Value> {
    let obj = node.as_object_mut().ok_or_else(parse_err)?;
    obj.insert("projectItems".to_string(), projects);
    Ok(node)
}

// ---------------------------------------------------------------------------------------------------------------
// Text of `pr view` / `issue view` in a pipe

/// gh's `actorDisplayName`: Copilot is `Copilot (AI)`, a bot is its login, a user with a name is `login (name)`.
pub(crate) fn actor_display_name(type_name: &str, login: &str, name: &str) -> String {
    if matches!(login, "copilot-pull-request-reviewer" | "copilot-swe-agent" | "Copilot") {
        return "Copilot (AI)".to_string();
    }
    if type_name == "Bot" {
        return login.to_string();
    }
    if !name.is_empty() {
        return format!("{login} ({name})");
    }
    login.to_string()
}

fn display_of(v: &Value) -> Res<String> {
    if v.is_null() {
        return Ok(String::new());
    }
    Ok(actor_display_name("", &loose_text(v, "login")?, &loose_text(v, "name")?))
}

/// `a, b, c`, with `, …` when the connection has more than it returned.
fn joined_with_more(names: Vec<String>, node: &Value, key: &str) -> Res<String> {
    let total = field(node, key)?.get("totalCount").and_then(Value::as_u64).unwrap_or(0) as usize;
    let more = total > names.len();
    let mut list = names.join(", ");
    if more {
        list.push_str(", …");
    }
    Ok(list)
}

pub(crate) fn assignee_list(node: &Value) -> Res<String> {
    let names = nodes_of(node, "assignees")?.iter().map(display_of).collect::<Res<Vec<_>>>()?;
    if names.is_empty() {
        return Ok(String::new());
    }
    joined_with_more(names, node, "assignees")
}

/// Label names sorted ignoring case (stable), as gh does.
pub(crate) fn sorted_label_names(node: &Value) -> Res<Vec<String>> {
    let mut names = nodes_of(node, "labels")?.iter().map(|l| text(l, "name")).collect::<Res<Vec<_>>>()?;
    names.sort_by_key(|n| n.to_lowercase());
    Ok(names)
}

/// gh's `prProjectList` / `issueProjectList` over the project items (no classic project cards on github.com).
pub(crate) fn project_list(node: &Value) -> Res<String> {
    let mut names = Vec::new();
    for item in node.get("projectItems").and_then(|p| p.get("nodes")).and_then(Value::as_array).into_iter().flatten() {
        if item.is_null() {
            continue;
        }
        let title = item.get("project").map(|p| loose_text(p, "title")).transpose()?.unwrap_or_default();
        let status = item.get("status").filter(|s| !s.is_null()).map(|s| loose_text(s, "name")).transpose()?.unwrap_or_default();
        names.push(format!("{title} ({})", if status.is_empty() { "No Status" } else { &status }));
    }
    Ok(names.join(", "))
}

fn reviewer_list(node: &Value) -> Res<String> {
    if field(node, "reviews")?.get("pageInfo").and_then(|p| p.get("hasNextPage")).and_then(Value::as_bool) == Some(true) {
        return Err(parse_err()); // gh preloads the other pages
    }
    let pr_author = match field(node, "author")? {
        Value::Null => String::new(),
        a => loose_text(a, "login")?,
    };
    // name -> (state, requested); a map in gh, so a later entry replaces an earlier one
    let mut states: Vec<(String, String)> = Vec::new();
    let mut set = |name: String, state: String| match states.iter_mut().find(|(n, _)| *n == name) {
        Some(slot) => slot.1 = state,
        None => states.push((name, state)),
    };
    for review in nodes_of(node, "reviews")? {
        let login = match field(review, "author")? {
            Value::Null => String::new(),
            a => loose_text(a, "login")?,
        };
        if login != pr_author {
            let name = actor_display_name("", &login, "");
            set(if name.is_empty() { "ghost".to_string() } else { name }, text(review, "state")?);
        }
    }
    for req in nodes_of(node, "reviewRequests")? {
        let r = field(req, "requestedReviewer")?;
        let type_name = loose_text(r, "__typename")?;
        let name = if type_name == "Team" {
            let org = r.get("organization").map(|o| loose_text(o, "login")).transpose()?.unwrap_or_default();
            format!("{org}/{}", loose_text(r, "slug")?)
        } else {
            actor_display_name(&type_name, &loose_text(r, "login")?, &loose_text(r, "name")?)
        };
        set(name, "REQUESTED".to_string());
    }
    states.retain(|(_, s)| s != "PENDING");
    // completed reviews first, requests last, each by name
    states.sort_by(|a, b| ((a.1 == "REQUESTED"), &a.0).cmp(&((b.1 == "REQUESTED"), &b.0)));
    let mut out = Vec::new();
    for (name, state) in states {
        let shown = match state.as_str() {
            "REQUESTED" => "Requested",
            "APPROVED" => "Approved",
            "CHANGES_REQUESTED" => "Changes requested",
            "COMMENTED" | "DISMISSED" => "Commented",
            _ => return Err(parse_err()), // gh title-cases an unknown state; not worth guessing
        };
        out.push(format!("{name} ({shown})"));
    }
    Ok(out.join(", "))
}

/// gh's `printRawPrPreview`.
fn view_text(node: &Value) -> Res<String> {
    let labels = {
        let names = sorted_label_names(node)?;
        if names.is_empty() { String::new() } else { joined_with_more(names, node, "labels")? }
    };
    let state = {
        let state = text(node, "state")?;
        if state == "OPEN" && boolean(node, "isDraft")? == Value::Bool(true) { "DRAFT".to_string() } else { state }
    };
    let milestone = match field(node, "milestone")? {
        Value::Null => String::new(),
        m => text(m, "title")?,
    };
    let auto_merge = match field(node, "autoMergeRequest")? {
        Value::Null => "disabled".to_string(),
        a => {
            let by = match field(a, "enabledBy")? {
                Value::Null => String::new(),
                b => loose_text(b, "login")?,
            };
            format!("enabled\t{by}\t{}", text(a, "mergeMethod")?.to_lowercase())
        }
    };
    let number = field(node, "number")?.as_u64().ok_or_else(parse_err)?;
    let mut out = String::new();
    out.push_str(&format!("title:\t{}\n", text(node, "title")?));
    out.push_str(&format!("state:\t{state}\n"));
    out.push_str(&format!("author:\t{}\n", display_of(field(node, "author")?)?));
    out.push_str(&format!("labels:\t{labels}\n"));
    out.push_str(&format!("assignees:\t{}\n", assignee_list(node)?));
    out.push_str(&format!("reviewers:\t{}\n", reviewer_list(node)?));
    out.push_str(&format!("projects:\t{}\n", project_list(node)?));
    out.push_str(&format!("milestone:\t{milestone}\n"));
    out.push_str(&format!("number:\t{number}\n"));
    out.push_str(&format!("url:\t{}\n", text(node, "url")?));
    out.push_str(&format!("additions:\t{}\n", field(node, "additions")?.as_u64().ok_or_else(parse_err)?));
    out.push_str(&format!("deletions:\t{}\n", field(node, "deletions")?.as_u64().ok_or_else(parse_err)?));
    out.push_str(&format!("auto-merge:\t{auto_merge}\n"));
    out.push_str("--\n");
    out.push_str(&text(node, "body")?);
    out.push('\n');
    Ok(out)
}

#[cfg(test)]
#[path = "prissue_tests.rs"]
mod prissue_tests;
