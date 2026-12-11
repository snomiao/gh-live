//! JSON output in gh's shape.
//!
//! Lane F. `project(value, fields) -> Value`, `to_gh_string(value) -> String` (sorted keys, compact, trailing
//! newline) and field validation against allowed sets. The skeleton has `validate_fields` (done) and placeholder
//! `project` / `to_gh_string` that are NOT yet gh-exact (no key sorting); nothing is graduated, so they cannot
//! reach a user.

use crate::compat::types::{Fallback, Reason, Res};
use serde_json::Value;

/// Keep only `fields` of a JSON object, in the order given. Placeholder: returns the object restricted to the
/// fields that exist (lane F: gh also emits `null`/empty shapes for fields it knows; match it).
pub fn project(value: &Value, fields: &[String]) -> Value {
    let Some(obj) = value.as_object() else { return value.clone() };
    let mut out = serde_json::Map::new();
    for f in fields {
        if let Some(v) = obj.get(f) { out.insert(f.clone(), v.clone()); }
    }
    Value::Object(out)
}

/// gh's `--json` text: keys sorted alphabetically at every level, compact, one trailing newline.
/// Placeholder: keeps insertion order (lane F: sort recursively).
pub fn to_gh_string(value: &Value) -> String {
    let mut s = value.to_string();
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

    #[test]
    fn fields_are_validated_against_the_whitelist() {
        let f = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(validate_fields(&f(&["number", "title"]), &["number", "title", "state"]).is_ok());
        assert_eq!(validate_fields(&f(&["number", "nope"]), &["number"]), Err(Fallback(Reason::Flag("--json nope".into()))));
    }

    #[test]
    fn placeholders_do_not_panic() {
        let v = json!({"a": 1, "b": 2});
        assert_eq!(project(&v, &["b".to_string(), "zz".to_string()]), json!({"b": 2}));
        assert!(to_gh_string(&v).ends_with('\n'));
    }
}
