//! Generic keyed diff helpers.
//!
//! Lane G. `diff_rows(prev, next) -> Vec<Change>`. The skeleton version is the straightforward implementation (so
//! the commands' `diff` can call it today); lane G may refine ordering and add property tests.

use crate::compat::types::{Change, Key, Row};
use std::collections::BTreeMap;

/// Changes that turn `prev` into `next`: an `Upsert` for every row that is new or whose text or JSON changed (in
/// `next` order), then a `Remove` for every key that left (in `prev` order).
pub fn diff_rows(prev: &[(Key, Row)], next: &[(Key, Row)]) -> Vec<Change> {
    let before: BTreeMap<&Key, &Row> = prev.iter().map(|(k, r)| (k, r)).collect();
    let after: BTreeMap<&Key, &Row> = next.iter().map(|(k, r)| (k, r)).collect();
    let mut changes: Vec<Change> = next
        .iter()
        .filter(|(k, r)| before.get(k) != Some(&r))
        .map(|(k, r)| Change::Upsert(k.clone(), r.clone()))
        .collect();
    changes.extend(prev.iter().filter(|(k, _)| !after.contains_key(k)).map(|(k, _)| Change::Remove(k.clone())));
    changes
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn r(key: &str, text: &str) -> (Key, Row) {
        (Key(key.into()), Row { text: text.into(), json: json!({ "k": key, "t": text }) })
    }

    #[test]
    fn new_changed_and_removed() {
        let prev = vec![r("1", "a"), r("2", "b"), r("3", "c")];
        let next = vec![r("4", "d"), r("1", "a"), r("2", "B")];
        assert_eq!(
            diff_rows(&prev, &next),
            vec![Change::Upsert(Key("4".into()), r("4", "d").1), Change::Upsert(Key("2".into()), r("2", "B").1), Change::Remove(Key("3".into()))]
        );
    }

    #[test]
    fn identical_snapshots_have_no_changes() {
        let a = vec![r("1", "a"), r("2", "b")];
        assert!(diff_rows(&a, &a.clone()).is_empty());
        assert!(diff_rows(&[], &[]).is_empty());
    }
}
