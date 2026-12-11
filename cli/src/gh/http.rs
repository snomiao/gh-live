//! The `ureq` transport.
//!
//! Lane C. `UreqTransport { agent, token_fn }: Transport`. Lazy token. Headers: `User-Agent: gh-live/<ver>`,
//! `Accept-Encoding: gzip`, `X-GitHub-Api-Version: 2022-11-28`, REST `Accept: application/vnd.github+json`.
//! Timeouts: connect 3 s, total 20 s. Link-header pagination. Never logs the token. `install_default()` once.
//! Maps every non-2xx to `Fallback(Http(code))` (except 304 on REST, returned to the caller).
//! The skeleton builds the agent (which proves the ureq features compile) and its methods fall back.

use crate::compat::types::{Fallback, Reason, Res, RestResp, Transport};
use serde_json::Value;
use std::time::Duration;

/// Produces the GitHub token when the first request needs one (`GH_TOKEN`, `GITHUB_TOKEN`, else `gh auth token`).
pub type TokenFn = Box<dyn Fn() -> Res<String> + Send + Sync>;

/// Install rustls' ring crypto provider once, before the first request: ureq is built with `rustls-no-provider`
/// and panics on the first HTTPS request without one. Safe to call more than once.
#[allow(deprecated)] // rustls 0.23.48 deprecates default_provider (no post-quantum groups); ring is the provider we ship
pub fn install_default() {
    rustls::crypto::ring::default_provider().install_default().ok();
}

/// `Transport` over a shared keep-alive `ureq::Agent`. Produced by the dispatcher, consumed by every command.
pub struct UreqTransport {
    pub agent: ureq::Agent,
    pub token_fn: TokenFn,
}

impl UreqTransport {
    /// An agent with the spec's timeouts (connect 3 s, total 20 s). Skeleton: the requests below are stubs.
    pub fn new(token_fn: TokenFn) -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(3)))
            .timeout_global(Some(Duration::from_secs(20)))
            .build();
        UreqTransport { agent: ureq::Agent::new_with_config(config), token_fn }
    }
}

impl Transport for UreqTransport {
    fn graphql(&self, query: &str, vars: &Value) -> Res<Value> {
        let _ = (query, vars);
        Err(Fallback(Reason::Todo("UreqTransport::graphql")))
    }

    fn rest(&self, path: &str, etag: Option<&str>) -> Res<RestResp> {
        let _ = (path, etag);
        Err(Fallback(Reason::Todo("UreqTransport::rest")))
    }

    fn rest_paged(&self, path: &str, max_items: usize) -> Res<Vec<Value>> {
        let _ = (path, max_items);
        Err(Fallback(Reason::Todo("UreqTransport::rest_paged")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skeleton_transport_falls_back_without_touching_the_network_or_token() {
        let t = UreqTransport::new(Box::new(|| panic!("the token must be fetched lazily")));
        assert!(t.graphql("{ viewer { login } }", &Value::Null).is_err());
        assert!(t.rest("/repos/a/b/actions/runs", None).is_err());
        assert!(t.rest_paged("/repos/a/b/actions/runs", 10).is_err());
    }
}
