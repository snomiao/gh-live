//! The graduation gate (spec 1.4).
//!
//! Lane B. `GRADUATED` lists the features served by default; any other feature is experimental and is served
//! only when `GH_LIVE_EXPERIMENTAL=1`. A feature is added to `GRADUATED` only in a PR that attaches a green parity
//! report (at least 20 distinct cases per feature, exact stdout and exit code). The skeleton starts empty: nothing
//! is graduated until parity says so.

pub use super::types::Feature;

/// Features served by default.
///
/// PARITY-A, `bun scripts/parity.ts` (gh 2.102.0 against gh-live with `GH_LIVE_EXPERIMENTAL=1`, stdout bytes and exit
/// code, each case run as two gh/gh-live pairs) on snomiao/otoji, snomiao/agent-yes, snolab/{lianki,CapsLockX,
/// liagent,caye} and public repos: zero mismatches, with this many served cases that matched
/// (passthrough cases, such as the empty text lists, are not counted):
/// PrListText 42, PrListJson 49, IssueListText 30, IssueListJson 38, RunListText 54, RunListJson 40,
/// PrViewJson 74, IssueViewJson 43, RunViewJson 50 (run of 2026-12-12, 443 cases in all).
///
/// PARITY-B, same harness and repos, 2026-12-12, zero mismatches, served cases that matched:
/// PrViewText 47, IssueViewText 41, PrChecksText 59 (exit codes 0:37 1:19 8:3), PrChecksJson 85,
/// RunViewText 80 (plain, `-v`, `--exit-status`; exit codes 0:73 1:7; failed, cancelled, skipped, in-progress and
/// queued runs, annotations).
///
/// Not graduated although their parity run is green (31 `pr checks --watch` cases on finished PRs, 31 `run watch`
/// cases on completed runs): `PrChecksWatch` and `RunWatch`. While something is pending they print a block only
/// when it changes (spec 1.3, a documented deviation: gh reprints every poll), which a byte-for-byte run cannot
/// show to be equal. Adding them is a decision to accept that deviation, not a parity result.
pub const GRADUATED: &[Feature] = &[
    Feature::PrListText,
    Feature::PrListJson,
    Feature::IssueListText,
    Feature::IssueListJson,
    Feature::RunListText,
    Feature::RunListJson,
    Feature::PrViewJson,
    Feature::IssueViewJson,
    Feature::RunViewJson,
    Feature::PrViewText,
    Feature::IssueViewText,
    Feature::RunViewText,
    Feature::PrChecksJson,
    Feature::PrChecksText,
];

/// Whether this feature may be served: graduated, or `GH_LIVE_EXPERIMENTAL=1`.
pub fn allowed(f: Feature) -> bool {
    allowed_with(f, GRADUATED, std::env::var("GH_LIVE_EXPERIMENTAL").ok().as_deref())
}

/// `allowed` with the graduated list and the value of `GH_LIVE_EXPERIMENTAL` passed in (so tests need no env
/// changes). Only the exact value `1` opens the experimental features.
pub fn allowed_with(f: Feature, graduated: &[Feature], experimental: Option<&str>) -> bool {
    graduated.contains(&f) || experimental == Some("1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn experimental_switch_opens_every_feature() {
        for f in Feature::ALL {
            assert!(allowed_with(f, GRADUATED, Some("1")));
            assert_eq!(allowed_with(f, GRADUATED, None), GRADUATED.contains(&f));
            assert_eq!(allowed_with(f, GRADUATED, Some("0")), GRADUATED.contains(&f));
            assert_eq!(allowed_with(f, GRADUATED, Some("")), GRADUATED.contains(&f));
            assert_eq!(allowed_with(f, GRADUATED, Some("true")), GRADUATED.contains(&f));
        }
    }

    #[test]
    fn the_graduated_set_is_the_fourteen_features_parity_passed() {
        // Adding to this list needs a green parity run (scripts/parity.ts); removing one is what a parity failure does.
        let expected = [
            Feature::PrListText, Feature::PrListJson, Feature::IssueListText, Feature::IssueListJson, Feature::RunListText,
            Feature::RunListJson, Feature::PrViewJson, Feature::IssueViewJson, Feature::RunViewJson,
            Feature::PrViewText, Feature::IssueViewText, Feature::RunViewText, Feature::PrChecksJson, Feature::PrChecksText,
        ];
        assert_eq!(GRADUATED, expected);
        for f in [Feature::RunWatch, Feature::PrChecksWatch, Feature::NoArgPr, Feature::JqSubset, Feature::FollowText, Feature::FollowJson] {
            assert!(!allowed_with(f, GRADUATED, None), "{f:?} is not graduated");
        }
    }

    #[test]
    fn graduated_features_are_served_by_default_and_only_those() {
        let graduated = [Feature::PrListText, Feature::RunListJson];
        for f in Feature::ALL {
            assert_eq!(allowed_with(f, &graduated, None), graduated.contains(&f), "{f:?}");
        }
    }
}
