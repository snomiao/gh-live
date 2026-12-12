//! JSON output in gh's shape.
//!
//! Lane F. `--json` in gh is Go's `json.Encoder` with `SetEscapeHTML(false)`, one compact line plus `\n`. What
//! decides the key order is how each value was built on the Go side:
//!
//! - gh's `ExportData` returns a `map[string]any` for the item, and Go sorts map keys. So the keys of the item
//!   (each PR, issue, run, check) are sorted, and so are the keys of every nested value that gh builds as a map:
//!   `author`, `mergedBy`, `statusCheckRollup[]`, `reviewRequests[]`, a run's `jobs[]` and `steps[]`.
//! - Nested values that are plain Go structs keep the struct's declared field order, and `omitempty` fields
//!   vanish when empty: `labels[]` (`id,name,description,color`), `assignees[]` (`id,login,name,databaseId`),
//!   `milestone` (`number,title,description,dueOn`), `headRepositoryOwner` (`id,name,login`, `id`/`name` omitted
//!   when empty), `headRepository` (`id,name,nameWithOwner`) and `latestReviews[]`. [`project`] puts these into
//!   that order, and [`to_gh_string`] leaves them as they are.
//!
//! The orders above are checked against real gh 2.102.0 output in `cli/tests/fixtures/render/` (every fixture
//! is read back through `project` + `to_gh_string` and must reproduce gh's bytes). The things taken from gh's
//! source but not seen in captured output are marked in the tests.

use crate::compat::types::{Fallback, Reason, Res};
use serde_json::{Map, Value};

/// `pr list --json` fields served (spec 4.1). gh accepts all of them.
pub const PR_LIST_FIELDS: &[&str] = &[
    "number", "title", "state", "isDraft", "closed", "headRefName", "baseRefName", "headRefOid", "author", "labels",
    "assignees", "createdAt", "updatedAt", "closedAt", "mergedAt", "url", "id", "body", "milestone",
    "isCrossRepository", "headRepositoryOwner",
];

/// `pr view --json` fields served (spec 4.3): the list fields plus the view-only ones.
pub const PR_VIEW_FIELDS: &[&str] = &[
    "number", "title", "state", "isDraft", "closed", "headRefName", "baseRefName", "headRefOid", "author", "labels",
    "assignees", "createdAt", "updatedAt", "closedAt", "mergedAt", "url", "id", "body", "milestone",
    "isCrossRepository", "headRepositoryOwner", "reviewDecision", "mergeable", "mergeStateStatus", "additions",
    "deletions", "changedFiles", "statusCheckRollup", "latestReviews", "reviewRequests", "mergedBy", "baseRefOid",
    "headRepository",
];

/// `issue list --json` fields served (spec 4.2).
pub const ISSUE_LIST_FIELDS: &[&str] = &[
    "number", "title", "state", "stateReason", "closed", "labels", "assignees", "author", "milestone", "createdAt",
    "updatedAt", "closedAt", "body", "url", "id",
];

/// `issue view --json` fields served (spec 4.4): the same as the list.
pub const ISSUE_VIEW_FIELDS: &[&str] = ISSUE_LIST_FIELDS;

/// `run list --json` fields served (spec 4.6).
pub const RUN_LIST_FIELDS: &[&str] = &[
    "attempt", "conclusion", "createdAt", "databaseId", "displayTitle", "event", "headBranch", "headSha", "name",
    "number", "startedAt", "status", "updatedAt", "url", "workflowDatabaseId", "workflowName",
];

/// `run view --json` fields served (spec 4.7): the list fields plus `jobs`.
pub const RUN_VIEW_FIELDS: &[&str] = &[
    "attempt", "conclusion", "createdAt", "databaseId", "displayTitle", "event", "headBranch", "headSha", "name",
    "number", "startedAt", "status", "updatedAt", "url", "workflowDatabaseId", "workflowName", "jobs",
];

/// `pr checks --json` fields served (spec 4.5).
pub const CHECKS_FIELDS: &[&str] = &[
    "bucket", "completedAt", "description", "event", "link", "name", "startedAt", "state", "workflow",
];

/// A nested value gh encodes as a Go struct: declared field order, and which fields drop out when empty.
struct Shape {
    order: &'static [&'static str],
    omit_empty: &'static [&'static str],
}

/// The struct shape of an item field, if gh prints it as a struct (see the module docs).
fn struct_shape(field: &str) -> Option<Shape> {
    let (order, omit_empty): (&'static [&'static str], &'static [&'static str]) = match field {
        "labels" => (&["id", "name", "description", "color"], &[]),
        "assignees" => (&["id", "login", "name", "databaseId"], &[]),
        "milestone" => (&["number", "title", "description", "dueOn"], &[]),
        "headRepositoryOwner" => (&["id", "name", "login"], &["id", "name"]),
        "headRepository" => (&["id", "name", "nameWithOwner", "databaseId", "viewerPermission"], &["databaseId", "viewerPermission"]),
        "latestReviews" => (
            &["id", "author", "authorAssociation", "body", "submittedAt", "includesCreatedEdit", "reactionGroups", "state", "url", "commit"],
            &["url"],
        ),
        _ => return None,
    };
    Some(Shape { order, omit_empty })
}

fn is_empty_value(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        Value::Number(n) => n.as_f64() == Some(0.0),
        _ => false,
    }
}

/// Put the keys of a struct-shaped value (or of each element of an array of them) into declared order and drop
/// empty `omitempty` fields. Keys the table does not know follow, in their given order.
fn reorder(v: &Value, shape: &Shape) -> Value {
    match v {
        Value::Array(a) => Value::Array(a.iter().map(|e| reorder(e, shape)).collect()),
        Value::Object(m) => {
            let mut out = Map::new();
            for k in shape.order {
                if let Some(x) = m.get(*k) {
                    if !(shape.omit_empty.contains(k) && is_empty_value(x)) {
                        out.insert((*k).to_string(), x.clone());
                    }
                }
            }
            for (k, x) in m {
                if !shape.order.contains(&k.as_str()) {
                    out.insert(k.clone(), x.clone());
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Keep only `fields` of a gh-shaped item (or of each item of an array), as gh's `--json` does.
///
/// Every requested field is present in the result: one the item lacks becomes `null`, so the key set always
/// equals what was asked for (a command that fetches all whitelisted fields never hits that). Struct-shaped
/// nested values are put into gh's field order. Key order of the result is not meaningful; [`to_gh_string`]
/// sorts.
pub fn project(value: &Value, fields: &[String]) -> Value {
    match value {
        Value::Array(a) => Value::Array(a.iter().map(|e| project(e, fields)).collect()),
        Value::Object(obj) => {
            let mut out = Map::new();
            for f in fields {
                let v = obj.get(f).cloned().unwrap_or(Value::Null);
                let v = match struct_shape(f) {
                    Some(shape) => reorder(&v, &shape),
                    None => v,
                };
                out.insert(f.clone(), v);
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Sort the keys of every object below `v` (Go sorts map keys byte-wise, like Rust's `String` order).
fn sorted_deep(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for k in keys {
                out.insert(k.clone(), sorted_deep(&m[k]));
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(sorted_deep).collect()),
        other => other.clone(),
    }
}

fn canonical_item(v: &Value) -> Value {
    let Value::Object(m) = v else { return sorted_deep(v) };
    let mut keys: Vec<&String> = m.keys().collect();
    keys.sort();
    let mut out = Map::new();
    for k in keys {
        let x = &m[k];
        // struct-shaped fields keep the order `project` gave them
        out.insert(k.clone(), if struct_shape(k).is_some() { x.clone() } else { sorted_deep(x) });
    }
    Value::Object(out)
}

/// The canonical form of a `--json` value, which is what a `Row.json` holds: item keys sorted (the item is the
/// value itself, or each element when it is an array), nested map values sorted, struct-shaped fields left in
/// the order [`project`] gave them.
pub fn canonical(value: &Value) -> Value {
    match value {
        Value::Array(a) => Value::Array(a.iter().map(canonical_item).collect()),
        other => canonical_item(other),
    }
}

/// gh's `--json` text without the newline: [`canonical`], compact, `<`, `>` and `&` unescaped (Go's
/// `SetEscapeHTML(false)`), and U+2028 / U+2029 escaped as Go does.
pub fn to_gh_compact(value: &Value) -> String {
    let s = serde_json::to_string(&canonical(value)).unwrap_or_else(|_| "null".to_string());
    if s.contains(['\u{2028}', '\u{2029}']) {
        s.replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029")
    } else {
        s
    }
}

/// gh's `--json` text: keys sorted (see the module docs), compact, one trailing newline.
///
/// Numbers print as serde_json prints them, which matches Go for the integers gh's fields hold (a float such
/// as `1.0` would differ; no whitelisted field is one).
pub fn to_gh_string(value: &Value) -> String {
    let mut s = to_gh_compact(value);
    s.push('\n');
    s
}

/// Every requested field must be in `allowed`; otherwise `Fallback(Flag)` so gh prints its own unknown-field list.
pub fn validate_fields(fields: &[String], allowed: &[&str]) -> Res<()> {
    match fields.iter().find(|f| !allowed.contains(&f.as_str())) {
        Some(bad) => Err(Fallback(Reason::Flag(format!("--json {bad}")))),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    macro_rules! fixture {
        ($name:literal) => {
            include_str!(concat!("../../tests/fixtures/render/", $name))
        };
    }

    /// Every captured `gh ... --json` output, byte for byte as gh printed it.
    const GOLDENS: &[(&str, &str)] = &[
        ("pr_list_all_fields", fixture!("pr_list_all_fields.json")),
        ("pr_list_number_title", fixture!("pr_list_number_title.json")),
        ("pr_list_open", fixture!("pr_list_open.json")),
        ("pr_list_open_otoji", fixture!("pr_list_open_otoji.json")),
        ("issue_list_all_fields", fixture!("issue_list_all_fields.json")),
        ("issue_list_open", fixture!("issue_list_open.json")),
        ("issue_milestone", fixture!("issue_milestone.json")),
        ("pr_view_latest_reviews", fixture!("pr_view_latest_reviews.json")),
        ("pr_view_review_requests", fixture!("pr_view_review_requests.json")),
        ("pr_view_assignees", fixture!("pr_view_assignees.json")),
        ("run_list_all_fields", fixture!("run_list_all_fields.json")),
        ("run_view_48755323884", fixture!("run_view_48755323884.json")),
        ("run_view_48754617857", fixture!("run_view_48754617857.json")),
        ("run_view_48750584739", fixture!("run_view_48750584739.json")),
        ("checks_otoji_166", fixture!("checks_otoji_166.json")),
        ("checks_agent_yes_688", fixture!("checks_agent_yes_688.json")),
    ];

    fn strings(v: &[&str]) -> Vec<String> { v.iter().map(|s| s.to_string()).collect() }

    /// Reverse the key order of every object, as a command that builds items in its own order might.
    fn scramble(v: &Value) -> Value {
        match v {
            Value::Object(m) => {
                let mut out = Map::new();
                for (k, x) in m.iter().rev() {
                    out.insert(k.clone(), scramble(x));
                }
                Value::Object(out)
            }
            Value::Array(a) => Value::Array(a.iter().map(scramble).collect()),
            other => other.clone(),
        }
    }

    fn item_keys(v: &Value) -> Vec<String> {
        let first = if v.is_array() { &v[0] } else { v };
        first.as_object().unwrap().keys().cloned().collect()
    }

    #[test]
    fn every_captured_gh_output_is_reproduced_byte_for_byte() {
        for (name, golden) in GOLDENS {
            assert!(golden.ends_with("]\n") || golden.ends_with("}\n"), "{name}: not a gh output");
            let parsed: Value = serde_json::from_str(golden).unwrap();
            let mut fields = item_keys(&parsed);
            fields.reverse();
            // as parsed (gh's own order), and with every object's keys reversed
            assert_eq!(to_gh_string(&project(&parsed, &fields)), *golden, "{name}");
            assert_eq!(to_gh_string(&project(&scramble(&parsed), &fields)), *golden, "{name} (scrambled)");
        }
    }

    #[test]
    fn captured_outputs_hold_the_structs_this_module_claims() {
        // the nested shapes the module docs list were all seen, not just read from gh's source
        let all: String = GOLDENS.iter().map(|(_, g)| *g).collect();
        for needle in [
            r#""labels":[{"id":"#,
            r#""assignees":[{"id":"#,
            r#""milestone":{"number":"#,
            r#""headRepositoryOwner":{"id":"#,
            r#""headRepository":{"id":"#,
            r#""latestReviews":[{"id":"#,
            r#""author":{"id":"#, // sorted map: id, is_bot, login, name
            r#""author":{"is_bot":true,"login":"#,
            r#""reviewRequests":[{"__typename":"User","login":"#,
            r#""statusCheckRollup":[{"__typename":"CheckRun","completedAt":"#,
            r#""headRepositoryOwner":{"id":"MDEyOk9yZ2FuaXphdGlvbjU5NzA0NzEx","login":"cli"}"#, // name omitted
        ] {
            assert!(all.contains(needle), "{needle}");
        }
    }

    #[test]
    fn whitelists_are_exactly_the_fields_gh_accepted_in_the_captures() {
        let keys = |name: &str| {
            let g = GOLDENS.iter().find(|(n, _)| *n == name).unwrap().1;
            let mut k = item_keys(&serde_json::from_str::<Value>(g).unwrap());
            k.sort();
            k
        };
        let sorted = |f: &[&str]| {
            let mut v = strings(f);
            v.sort();
            v
        };
        assert_eq!(keys("pr_list_all_fields"), sorted(PR_VIEW_FIELDS));
        assert_eq!(keys("issue_list_all_fields"), sorted(ISSUE_LIST_FIELDS));
        assert_eq!(keys("issue_list_all_fields"), sorted(ISSUE_VIEW_FIELDS));
        assert_eq!(keys("run_list_all_fields"), sorted(RUN_LIST_FIELDS));
        assert_eq!(keys("run_view_48754617857"), sorted(RUN_VIEW_FIELDS));
        assert_eq!(keys("checks_otoji_166"), sorted(CHECKS_FIELDS));
        // the PR list set is a prefix of the view set, and the run list set of the run view set
        assert_eq!(&PR_VIEW_FIELDS[..PR_LIST_FIELDS.len()], PR_LIST_FIELDS);
        assert_eq!(&RUN_VIEW_FIELDS[..RUN_LIST_FIELDS.len()], RUN_LIST_FIELDS);
    }

    #[test]
    fn projecting_a_subset_matches_a_gh_call_for_that_subset() {
        let all: Value = serde_json::from_str(fixture!("pr_list_all_fields.json")).unwrap();
        // gh pr list --json number,title (title asked first): sorted, so number comes first
        let got = to_gh_string(&project(&all, &strings(&["title", "number"])));
        assert_eq!(got, fixture!("pr_list_number_title.json"));
    }

    #[test]
    fn missing_fields_become_null_and_duplicates_collapse() {
        let item = json!({"b": 1});
        assert_eq!(to_gh_string(&project(&item, &strings(&["z", "b", "b"]))), "{\"b\":1,\"z\":null}\n");
    }

    #[test]
    fn keys_sort_bytewise_at_every_level_except_struct_shapes() {
        let v = json!({"b": {"y": 1, "x": [{"d": 1, "c": 2}]}, "a": 0, "_t": 1, "Z": 2, "labels": [{"name": "n", "id": "i"}]});
        assert_eq!(
            to_gh_string(&v),
            "{\"Z\":2,\"_t\":1,\"a\":0,\"b\":{\"x\":[{\"c\":2,\"d\":1}],\"y\":1},\"labels\":[{\"name\":\"n\",\"id\":\"i\"}]}\n"
        );
        // project() is what puts labels into gh's order
        let p = project(&v, &strings(&["labels"]));
        assert_eq!(to_gh_string(&p), "{\"labels\":[{\"id\":\"i\",\"name\":\"n\"}]}\n");
    }

    #[test]
    fn items_of_an_array_are_sorted_and_empty_values_print() {
        assert_eq!(to_gh_string(&json!([])), "[]\n");
        assert_eq!(to_gh_string(&json!([{"b": null, "a": []}, {"a": {}}])), "[{\"a\":[],\"b\":null},{\"a\":{}}]\n");
        assert_eq!(to_gh_string(&Value::Null), "null\n");
    }

    #[test]
    fn omitempty_fields_drop_out_of_structs() {
        let v = json!({"headRepositoryOwner": {"login": "cli", "name": "", "id": "X"}, "headRepository": {"nameWithOwner": "a/b", "id": "I", "name": "b", "databaseId": 0, "viewerPermission": ""}});
        let p = project(&v, &strings(&["headRepositoryOwner", "headRepository"]));
        assert_eq!(
            to_gh_string(&p),
            "{\"headRepository\":{\"id\":\"I\",\"name\":\"b\",\"nameWithOwner\":\"a/b\"},\"headRepositoryOwner\":{\"id\":\"X\",\"login\":\"cli\"}}\n"
        );
        // a non-empty omitempty value stays; a zero in a field that is not omitempty stays
        let a = json!({"assignees": [{"databaseId": 0, "name": "", "login": "u", "id": "i"}], "latestReviews": [{"url": "u", "state": "S", "id": ""}]});
        assert_eq!(
            to_gh_string(&project(&a, &strings(&["assignees", "latestReviews"]))),
            "{\"assignees\":[{\"id\":\"i\",\"login\":\"u\",\"name\":\"\",\"databaseId\":0}],\"latestReviews\":[{\"id\":\"\",\"state\":\"S\",\"url\":\"u\"}]}\n"
        );
    }

    #[test]
    fn strings_are_escaped_like_gos_encoder_without_html_escaping() {
        // From Go's encoding/json (SetEscapeHTML(false)), not from a gh capture other than <, >, &, \r and \n,
        // which the PR bodies in the fixtures contain.
        let v = json!({"s": "<a href=\"x\">&</a>\u{2028}\u{2029}\r\n\t\u{8}\u{c}\u{1}\u{7f}\\/é🤖"});
        assert_eq!(
            to_gh_string(&v),
            "{\"s\":\"<a href=\\\"x\\\">&</a>\\u2028\\u2029\\r\\n\\t\\b\\f\\u0001\u{7f}\\\\/é🤖\"}\n"
        );
    }

    #[test]
    fn integers_print_plainly() {
        let v = json!({"a": 48755323884u64, "b": -1, "c": 0, "d": true, "e": null});
        assert_eq!(to_gh_string(&v), "{\"a\":48755323884,\"b\":-1,\"c\":0,\"d\":true,\"e\":null}\n");
    }

    #[test]
    fn fields_are_validated_against_the_whitelist() {
        let f = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(validate_fields(&f(&["number", "title"]), &["number", "title", "state"]).is_ok());
        assert_eq!(validate_fields(&f(&["number", "nope"]), &["number"]), Err(Fallback(Reason::Flag("--json nope".into()))));
        assert!(validate_fields(&f(&["jobs"]), RUN_VIEW_FIELDS).is_ok());
        assert!(validate_fields(&f(&["jobs"]), RUN_LIST_FIELDS).is_err());
        assert!(validate_fields(&f(&["comments"]), PR_VIEW_FIELDS).is_err());
    }
}
