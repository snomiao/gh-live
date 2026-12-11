//! The graduation gate (spec 1.4).
//!
//! Lane B. `GRADUATED` lists the features served by default; any other feature is experimental and is served
//! only when `GH_LIVE_EXPERIMENTAL=1`. A feature is added to `GRADUATED` only in a PR that attaches a green parity
//! report (at least 20 distinct cases per feature, exact stdout and exit code). The skeleton starts empty: nothing
//! is graduated until parity says so.

pub use super::types::Feature;

/// Features served by default. Empty until parity reports are attached; the intended 0.5.0 set is in spec 1.4.
pub const GRADUATED: &[Feature] = &[];

/// Whether this feature may be served: graduated, or `GH_LIVE_EXPERIMENTAL=1`.
pub fn allowed(f: Feature) -> bool {
    allowed_with(f, std::env::var("GH_LIVE_EXPERIMENTAL").ok().as_deref())
}

/// `allowed` with the value of `GH_LIVE_EXPERIMENTAL` passed in (so tests need no env changes).
fn allowed_with(f: Feature, experimental: Option<&str>) -> bool {
    GRADUATED.contains(&f) || experimental == Some("1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn experimental_switch_opens_every_feature() {
        for f in Feature::ALL {
            assert!(allowed_with(f, Some("1")));
            assert_eq!(allowed_with(f, None), GRADUATED.contains(&f));
            assert_eq!(allowed_with(f, Some("0")), GRADUATED.contains(&f));
            assert_eq!(allowed_with(f, Some("")), GRADUATED.contains(&f));
        }
    }
}
