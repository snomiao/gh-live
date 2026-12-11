//! GraphQL query strings.
//!
//! Lane D. `pr_list(fields)`, `pr_view(fields)`, `issue_list(fields)`, `issue_view(fields)`, `pr_checks()`. Copy the
//! exact selections from `GH_DEBUG=api gh ...` output at gh 2.102.0 (cli/cli is MIT: keep the attribution comment),
//! with a field-name-to-fragment map. `fields` are the requested `--json` field names (empty for text mode, which
//! needs the text columns). The skeleton returns empty strings; commands that use them fall back before sending.

/// `pullRequests(...)` list query for these JSON fields. Skeleton stub: empty.
pub fn pr_list(fields: &[String]) -> String {
    let _ = fields;
    String::new()
}

/// Single-PR query. Skeleton stub: empty.
pub fn pr_view(fields: &[String]) -> String {
    let _ = fields;
    String::new()
}

/// `issues(...)` list query. Skeleton stub: empty.
pub fn issue_list(fields: &[String]) -> String {
    let _ = fields;
    String::new()
}

/// Single-issue query. Skeleton stub: empty.
pub fn issue_view(fields: &[String]) -> String {
    let _ = fields;
    String::new()
}

/// A PR's head commit `statusCheckRollup.contexts`. Skeleton stub: empty.
pub fn pr_checks() -> String {
    String::new()
}
