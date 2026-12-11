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
/// The rest of the 0.5.0 set in spec 1.4 (`PrChecksJson`) is graduated by its own parity run.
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
    fn the_graduated_set_is_the_nine_features_parity_passed() {
        // Adding to this list needs a green parity run (scripts/parity.ts); removing one is what a parity failure does.
        let expected = [
            Feature::PrListText, Feature::PrListJson, Feature::IssueListText, Feature::IssueListJson, Feature::RunListText,
            Feature::RunListJson, Feature::PrViewJson, Feature::IssueViewJson, Feature::RunViewJson,
        ];
        assert_eq!(GRADUATED, expected);
        for f in [Feature::PrViewText, Feature::IssueViewText, Feature::RunViewText, Feature::RunWatch, Feature::PrChecksText,
                  Feature::PrChecksWatch, Feature::NoArgPr, Feature::JqSubset, Feature::FollowText, Feature::FollowJson] {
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
