//! Tab-separated rows, label joins and state strings.
//!
//! Lane F. gh prints a list to a pipe through go-gh's TSV table printer: the columns raw (no truncation, no
//! escaping of tabs) joined by one tab and ended with `\n`, times as RFC3339. The helpers here are the column
//! logic of `pr list`, `issue list` and `run list` in that mode; `*_row` build a whole row from the gh-shaped
//! JSON item and are checked against rows captured from gh 2.102.0 (`cli/tests/fixtures/render/`).

use super::time::{elapsed, format_rfc3339, parse_rfc3339};
use serde_json::Value;

/// Join columns with a tab (no trailing newline).
pub fn row(cols: &[&str]) -> String { cols.join("\t") }

/// Label names joined with `", "`; no labels is the empty string.
pub fn join_labels(names: &[String]) -> String { names.join(", ") }

/// The state column of a PR or issue: `OPEN`, `MERGED`, `CLOSED`, or `DRAFT` for an open draft.
pub fn state_string(state: &str, is_draft: bool) -> String {
    if state == "OPEN" && is_draft { "DRAFT".to_string() } else { state.to_string() }
}

/// gh's `text.RemoveExcessiveWhitespace`: trim (Unicode white space), then each run of `[\t\n\f\r ]` becomes one
/// space. Go's `\s` leaves `\v` and non-ASCII spaces inside the text alone, and so does this.
pub fn remove_excessive_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_run = false;
    for c in s.trim().chars() {
        if matches!(c, '\t' | '\n' | '\u{c}' | '\r' | ' ') {
            if !in_run { out.push(' '); }
            in_run = true;
        } else {
            out.push(c);
            in_run = false;
        }
    }
    out
}

/// gh's `PullRequest.HeadLabel`: `owner:branch` for a PR from a fork, else the branch.
pub fn head_label(is_cross_repository: bool, head_owner_login: &str, head_ref_name: &str) -> String {
    if is_cross_repository { format!("{head_owner_login}:{head_ref_name}") } else { head_ref_name.to_string() }
}

fn str_of<'a>(item: &'a Value, key: &str) -> Option<&'a str> { item.get(key)?.as_str() }

/// A JSON time as gh's non-TTY table prints it (`t.Format(time.RFC3339)`).
fn time_col(item: &Value, key: &str) -> Option<String> { parse_rfc3339(str_of(item, key)?).map(format_rfc3339) }

/// The text row of a `pr list` item (needs `number title headRefName state isDraft isCrossRepository
/// headRepositoryOwner createdAt`): `number TAB title TAB head TAB STATE TAB createdAt`. The time is the
/// creation time, not the update time. `None` when a field is missing or has an unexpected type.
pub fn pr_list_row(item: &Value) -> Option<String> {
    let head = head_label(
        item.get("isCrossRepository")?.as_bool()?,
        str_of(item.get("headRepositoryOwner")?, "login")?,
        str_of(item, "headRefName")?,
    );
    let state = state_string(str_of(item, "state")?, item.get("isDraft")?.as_bool()?);
    let title = remove_excessive_whitespace(str_of(item, "title")?);
    Some(row(&[&item.get("number")?.as_u64()?.to_string(), &title, &head, &state, &time_col(item, "createdAt")?]))
}

/// The text row of an `issue list` item (needs `number state title labels updatedAt`):
/// `number TAB STATE TAB title TAB labels TAB updatedAt`. No labels leaves an empty column.
pub fn issue_list_row(item: &Value) -> Option<String> {
    let labels: Vec<String> = item.get("labels")?.as_array()?.iter().map(|l| str_of(l, "name").map(str::to_string)).collect::<Option<_>>()?;
    let title = remove_excessive_whitespace(str_of(item, "title")?);
    Some(row(&[&item.get("number")?.as_u64()?.to_string(), str_of(item, "state")?, &title, &join_labels(&labels), &time_col(item, "updatedAt")?]))
}

/// The text row of a `run list` item (needs `status conclusion displayTitle workflowName headBranch event
/// databaseId startedAt createdAt updatedAt`):
/// `status conclusion title workflow branch event id elapsed startedAt`.
///
/// Like gh, a run with no start time uses its creation time; a completed run's elapsed time is
/// `updatedAt - start`, any other run's is `now_secs - start`, and a negative one is `0s`. `None` when a field is
/// missing or has an unexpected type.
pub fn run_list_row(item: &Value, now_secs: i64) -> Option<String> {
    let status = str_of(item, "status")?;
    let mut start = str_of(item, "startedAt")?;
    if parse_rfc3339(start)? <= ZERO_TIME_SECS {
        start = str_of(item, "createdAt")?;
    }
    let start_secs = parse_rfc3339(start)?;
    let end = if status == "completed" { parse_rfc3339(str_of(item, "updatedAt")?)? } else { now_secs };
    Some(row(&[
        status,
        str_of(item, "conclusion")?,
        str_of(item, "displayTitle")?,
        str_of(item, "workflowName")?,
        str_of(item, "headBranch")?,
        str_of(item, "event")?,
        &item.get("databaseId")?.as_u64()?.to_string(),
        &elapsed(end - start_secs),
        &format_rfc3339(start_secs),
    ]))
}

/// `0001-01-01T00:00:00Z`: what gh prints for a time that was never set, and Go's `IsZero`.
const ZERO_TIME_SECS: i64 = -62_135_596_800;

#[cfg(test)]
mod tests {
    use super::*;

    fn items(json: &str) -> Vec<Value> { serde_json::from_str::<Vec<Value>>(json).unwrap() }

    fn check_rows(name: &str, json: &str, golden: &str, build: impl Fn(&Value) -> Option<String>) {
        let items = items(json);
        let lines: Vec<&str> = golden.lines().collect();
        assert!(golden.ends_with('\n'), "{name}: golden has no final newline");
        assert_eq!(items.len(), lines.len(), "{name}: row count");
        assert!(!lines.is_empty());
        for (item, line) in items.iter().zip(&lines) {
            assert_eq!(build(item).as_deref(), Some(*line), "{name}");
        }
    }

    #[test]
    fn rows_and_states() {
        assert_eq!(row(&["1", "a", "", "b"]), "1\ta\t\tb");
        assert_eq!(join_labels(&["bug".into(), "ui".into()]), "bug, ui");
        assert_eq!(join_labels(&[]), "");
        assert_eq!(state_string("OPEN", true), "DRAFT");
        assert_eq!(state_string("OPEN", false), "OPEN");
        assert_eq!(state_string("MERGED", true), "MERGED");
        assert_eq!(state_string("CLOSED", true), "CLOSED");
    }

    #[test]
    fn whitespace_collapses_like_gh() {
        assert_eq!(remove_excessive_whitespace("  a \t b\n\nc  "), "a b c");
        assert_eq!(remove_excessive_whitespace("plain title"), "plain title");
        assert_eq!(remove_excessive_whitespace(""), "");
        assert_eq!(remove_excessive_whitespace(" \t\n "), "");
        assert_eq!(remove_excessive_whitespace("a\r\nb\u{c}c"), "a b c");
        // Go's \s has no \v and no non-ASCII spaces; TrimSpace trims them only at the ends
        assert_eq!(remove_excessive_whitespace("a\u{b}b"), "a\u{b}b");
        assert_eq!(remove_excessive_whitespace("a\u{a0}\u{a0}b"), "a\u{a0}\u{a0}b");
        assert_eq!(remove_excessive_whitespace("\u{a0}a\u{3000}"), "a");
    }

    #[test]
    fn head_label_marks_forks() {
        assert_eq!(head_label(false, "snomiao", "main"), "main");
        assert_eq!(head_label(true, "takusym", "feat/x"), "takusym:feat/x");
    }

    #[test]
    fn pr_list_rows_match_gh() {
        let text = include_str!("../../tests/fixtures/render/pr_list_open.txt");
        check_rows("agent-yes", include_str!("../../tests/fixtures/render/pr_list_open.json"), text, pr_list_row);
        // fork, draft and plain rows are all in the capture
        assert!(text.contains("\tDRAFT\t") && text.contains("takusym:") && text.contains("\tOPEN\t"));
        check_rows(
            "otoji",
            include_str!("../../tests/fixtures/render/pr_list_open_otoji.json"),
            include_str!("../../tests/fixtures/render/pr_list_open_otoji.txt"),
            pr_list_row,
        );
    }

    #[test]
    fn pr_list_time_column_is_the_creation_time() {
        let all = items(include_str!("../../tests/fixtures/render/pr_list_all_fields.json"));
        // a PR whose createdAt and updatedAt differ must print createdAt
        let item = all.iter().find(|i| i["createdAt"] != i["updatedAt"]).expect("fixture has an updated PR");
        let got = pr_list_row(item).unwrap();
        assert!(got.ends_with(item["createdAt"].as_str().unwrap()), "{got}");
        assert!(!got.ends_with(item["updatedAt"].as_str().unwrap()));
    }

    #[test]
    fn issue_list_rows_match_gh() {
        let text = include_str!("../../tests/fixtures/render/issue_list_open.txt");
        check_rows("agent-yes", include_str!("../../tests/fixtures/render/issue_list_open.json"), text, issue_list_row);
        // rows with labels and rows without (two adjacent tabs) are both in the capture
        assert!(text.lines().any(|l| l.split('\t').nth(3) == Some("")));
        assert!(text.lines().any(|l| l.split('\t').nth(3).is_some_and(|c| !c.is_empty())));
    }

    #[test]
    fn issue_labels_join_with_comma_space() {
        let item = serde_json::json!({"number": 7, "state": "OPEN", "title": "t", "updatedAt": "2024-02-29T01:02:03Z",
            "labels": [{"name": "bug"}, {"name": "help wanted"}]});
        assert_eq!(issue_list_row(&item).unwrap(), "7\tOPEN\tt\tbug, help wanted\t2024-02-29T01:02:03Z");
    }

    #[test]
    fn run_list_rows_match_gh() {
        let text = include_str!("../../tests/fixtures/render/run_list.txt");
        let now = parse_rfc3339("2026-12-11T14:40:00Z").unwrap();
        check_rows("otoji", include_str!("../../tests/fixtures/render/run_list_all_fields.json"), text, |i| run_list_row(i, now));
        assert!(text.contains("18m23s") && text.contains("\t0s\t"));
    }

    #[test]
    fn run_list_row_for_runs_in_progress() {
        let mut item = serde_json::json!({
            "status": "in_progress", "conclusion": "", "displayTitle": "ci", "workflowName": "ci", "headBranch": "main",
            "event": "push", "databaseId": 5, "createdAt": "2024-02-29T10:00:00Z", "startedAt": "2024-02-29T10:00:05Z",
            "updatedAt": "2024-02-29T10:01:00Z",
        });
        let now = parse_rfc3339("2024-02-29T10:18:28Z").unwrap();
        assert_eq!(run_list_row(&item, now).unwrap(), "in_progress\t\tci\tci\tmain\tpush\t5\t18m23s\t2024-02-29T10:00:05Z");
        // not started yet: the creation time is the start, and a clock behind it prints 0s
        item["startedAt"] = Value::from("0001-01-01T00:00:00Z");
        item["status"] = Value::from("queued");
        assert_eq!(run_list_row(&item, now).unwrap(), "queued\t\tci\tci\tmain\tpush\t5\t18m28s\t2024-02-29T10:00:00Z");
        assert!(run_list_row(&item, now - 3600).unwrap().contains("\t0s\t"));
        // a bad shape is None, never a guess
        item["databaseId"] = Value::from("five");
        assert_eq!(run_list_row(&item, now), None);
    }

    #[test]
    fn rows_of_the_wrong_shape_are_none() {
        assert_eq!(pr_list_row(&serde_json::json!({})), None);
        assert_eq!(issue_list_row(&serde_json::json!({"number": 1})), None);
    }
}
