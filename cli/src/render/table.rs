//! Tab-separated rows, label joins and state strings.
//!
//! Lane F. Tab-row helpers, label join `", "`, state strings (`OPEN/MERGED/CLOSED/DRAFT`). The skeleton versions
//! are the obvious ones; lane F checks them against the goldens.

/// Join columns with a tab (no trailing newline).
pub fn row(cols: &[&str]) -> String { cols.join("\t") }

/// Label names joined with `", "`; no labels is the empty string.
pub fn join_labels(names: &[String]) -> String { names.join(", ") }

/// The state column of a PR or issue: `OPEN`, `MERGED`, `CLOSED`, or `DRAFT` for an open draft.
pub fn state_string(state: &str, is_draft: bool) -> String {
    if state == "OPEN" && is_draft { "DRAFT".to_string() } else { state.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_and_states() {
        assert_eq!(row(&["1", "a", "", "b"]), "1\ta\t\tb");
        assert_eq!(join_labels(&["bug".into(), "ui".into()]), "bug, ui");
        assert_eq!(join_labels(&[]), "");
        assert_eq!(state_string("OPEN", true), "DRAFT");
        assert_eq!(state_string("OPEN", false), "OPEN");
        assert_eq!(state_string("MERGED", true), "MERGED");
    }
}
