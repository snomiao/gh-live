//! The `ureq` transport.
//!
//! Lane C. `UreqTransport` implements `Transport` over one shared keep-alive `ureq::Agent`. The token is fetched
//! lazily (on the first request) through a `TokenFn` and cached, and it never appears in `Debug`, `Display`, errors
//! or traces. Every response is read with `http_status_as_error(false)`, so we see the status and the rate-limit
//! headers, and then map them ourselves: any non-2xx is `Fallback(Http(code))` (except 304 on `rest`, which is
//! returned to the caller). A failure below HTTP (DNS, connect, TLS, timeout, unreadable body) is
//! `Fallback(Http(0))`, since `Reason` has no transport variant. Redirects are not followed (an `Authorization`
//! header must never travel to another host), so a 301 for a renamed repo is `Http(301)` and gh handles it.
//!
//! Test hook: `GH_LIVE_API_BASE` replaces `https://api.github.com`, but only when it starts with
//! `http://127.0.0.1` (see `pick_base`). Tests normally call `UreqTransport::with_base` instead, which does not
//! depend on the process environment.

use crate::compat::types::{Fallback, Reason, Res, RestResp, Transport};
use serde_json::Value;
use std::fmt;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Mutex, Once};
use std::time::Duration;

const API_BASE: &str = "https://api.github.com";
const API_VERSION: &str = "2022-11-28";

/// Produces the GitHub token when the first request needs one (`GH_TOKEN`, `GITHUB_TOKEN`, else `gh auth token`).
/// `default_token_fn()` is the production one. The returned string is wrapped in a `Token` at once.
pub type TokenFn = Box<dyn Fn() -> Res<String> + Send + Sync>;

/// A GitHub token. `Debug` and `Display` print `<redacted>`; the only way to read it is `expose`.
#[derive(Clone)]
pub struct Token(String);

impl Token {
    pub fn new(s: impl Into<String>) -> Self {
        Token(s.into())
    }
    /// The secret. Only the Authorization header builder and `default_token_fn` call this.
    pub fn expose(&self) -> &str {
        &self.0
    }
}
impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}
impl fmt::Display for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Token resolution: `GH_TOKEN`, then `GITHUB_TOKEN`, then `<gh> auth token --hostname github.com` (trimmed).
/// `env` reads the environment and `gh` is the real gh, both injected for tests. Empty values count as unset.
/// Any failure is `Fallback(NoToken)`; gh's stderr is discarded so a token can never leak through it.
pub fn resolve_token(env: &dyn Fn(&str) -> Option<String>, gh: Option<&std::path::Path>) -> Res<Token> {
    for var in ["GH_TOKEN", "GITHUB_TOKEN"] {
        if let Some(v) = env(var).map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
            return Ok(Token(v));
        }
    }
    let gh = gh.ok_or(Fallback(Reason::NoToken))?;
    let out = std::process::Command::new(gh)
        .args(["auth", "token", "--hostname", "github.com"])
        .env("GH_LIVE_ACTIVE", "1")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|_| Fallback(Reason::NoToken))?;
    if !out.status.success() {
        return Err(Fallback(Reason::NoToken));
    }
    let tok = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if tok.is_empty() {
        Err(Fallback(Reason::NoToken))
    } else {
        Ok(Token(tok))
    }
}

/// The production `TokenFn`: the process environment and the real gh located by `compat::realgh`.
pub fn default_token_fn() -> TokenFn {
    Box::new(|| {
        let gh = crate::compat::realgh::find_real_gh();
        resolve_token(&|k| std::env::var(k).ok(), gh.as_deref()).map(|t| t.expose().to_string())
    })
}

/// Install rustls' ring crypto provider once, before the first request: ureq is built with `rustls-no-provider`
/// and panics on the first HTTPS request without one. Safe to call more than once (guarded by `Once`).
#[allow(deprecated)] // rustls 0.23.48 deprecates default_provider (no post-quantum groups); ring is the provider we ship
pub fn install_default() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        rustls::crypto::ring::default_provider().install_default().ok();
    });
}

/// Whether `base` is `http://127.0.0.1`, an optional `:port` of digits, then the end or a `/path`. Anything else
/// after the host (`@`, `.evil.example`, a second `:`) means the real host is not loopback: `http://127.0.0.1:1@evil`
/// has the host `evil`.
fn is_loopback_base(base: &str) -> bool {
    const LOOPBACK: &str = "http://127.0.0.1";
    let Some(rest) = base.strip_prefix(LOOPBACK) else { return false };
    let after_port = match rest.strip_prefix(':') {
        Some(r) => {
            let digits = r.bytes().take_while(u8::is_ascii_digit).count();
            if digits == 0 { return false; }
            &r[digits..]
        }
        None => rest,
    };
    after_port.is_empty() || after_port.starts_with('/')
}

/// The API base: `GH_LIVE_API_BASE` only when it is plain `http://127.0.0.1` (optionally with a port and path), else
/// GitHub. `http://127.0.0.1.evil.example` and `http://127.0.0.1:1@evil.example` are not loopback and are refused.
pub fn pick_base(over: Option<&str>) -> String {
    match over.map(str::trim) {
        Some(b) if is_loopback_base(b) => b.trim_end_matches('/').to_string(),
        _ => API_BASE.to_string(),
    }
}

/// What the last responses said about the rate limit. `remaining < 0` means unknown, `retry_after == 0` means none.
/// The `Transport` trait only returns data or a `Fallback`, so a watch loop that wants to honour `retry-after` after
/// a 403/429 reads it here (`last_rate`), right after the failed fetch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RateInfo {
    pub remaining: i64,
    pub retry_after: u64,
}

struct RateState {
    remaining: AtomicI64,
    retry_after: AtomicU64,
}
impl RateState {
    const fn new() -> Self {
        RateState { remaining: AtomicI64::new(-1), retry_after: AtomicU64::new(0) }
    }
    fn record(&self, remaining: Option<u32>, retry_after: Option<u64>) {
        if let Some(r) = remaining {
            self.remaining.store(i64::from(r), Ordering::Relaxed);
        }
        // retry-after only comes on the failing response: a later success clears it.
        self.retry_after.store(retry_after.unwrap_or(0), Ordering::Relaxed);
    }
    fn get(&self) -> RateInfo {
        RateInfo { remaining: self.remaining.load(Ordering::Relaxed), retry_after: self.retry_after.load(Ordering::Relaxed) }
    }
}

/// Process-wide copy of the latest rate info from any `UreqTransport` (one transport per process in practice).
static LAST: RateState = RateState::new();

/// The most recent rate-limit headers seen by any transport in this process.
pub fn last_rate() -> RateInfo {
    LAST.get()
}

/// A response before status mapping.
struct Raw {
    status: u16,
    etag: Option<String>,
    link_next: Option<String>,
    rl_remaining: Option<u32>,
    retry_after: Option<u64>,
    body: String,
}

/// `Transport` over a shared keep-alive `ureq::Agent`. Produced by the dispatcher, consumed by every command.
pub struct UreqTransport {
    pub agent: ureq::Agent,
    pub token_fn: TokenFn,
    base: String,
    token: Mutex<Option<Token>>,
    rate: RateState,
}

impl fmt::Debug for UreqTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UreqTransport").field("base", &self.base).field("token", &"<redacted>").finish()
    }
}

impl UreqTransport {
    /// An agent with the spec's timeouts (connect 3 s, total 20 s). The base comes from `GH_LIVE_API_BASE` (loopback
    /// only) or is GitHub's. Nothing is fetched here, neither the token nor the network.
    pub fn new(token_fn: TokenFn) -> Self {
        Self::with_base(token_fn, &pick_base(std::env::var("GH_LIVE_API_BASE").ok().as_deref()))
    }

    /// Same, with an explicit base URL. Used by tests; production code calls `new`.
    pub fn with_base(token_fn: TokenFn, base: &str) -> Self {
        install_default();
        let mut cfg = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(3)))
            .timeout_global(Some(Duration::from_secs(20)))
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false);
        if is_loopback_base(base) {
            cfg = cfg.proxy(None); // a fake server on loopback must not go through a proxy from the environment
        }
        UreqTransport {
            agent: ureq::Agent::new_with_config(cfg.build()),
            token_fn,
            base: base.trim_end_matches('/').to_string(),
            token: Mutex::new(None),
            rate: RateState::new(),
        }
    }

    /// The rate-limit headers of this transport's latest response.
    pub fn rate(&self) -> RateInfo {
        self.rate.get()
    }

    /// The token, fetched on first use and cached.
    fn token(&self) -> Res<Token> {
        let mut slot = self.token.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = slot.as_ref() {
            return Ok(t.clone());
        }
        let t = Token((self.token_fn)()?);
        *slot = Some(t.clone());
        Ok(t)
    }

    fn url(&self, path: &str) -> String {
        if path.starts_with('/') {
            format!("{}{}", self.base, path)
        } else {
            format!("{}/{}", self.base, path)
        }
    }

    /// One request, no status mapping. `body` makes it a POST with a JSON content type. `auth` false skips the
    /// token (and the token fn): used only by the TLS smoke test. Network-level failures are `Http(0)`.
    fn exec(&self, url: &str, etag: Option<&str>, body: Option<&str>, auth: bool) -> Res<Raw> {
        let bearer = if auth { Some(format!("Bearer {}", self.token()?.expose())) } else { None };
        let ua = concat!("gh-live/", env!("CARGO_PKG_VERSION"));
        let result = if let Some(body) = body {
            let mut req = self.agent.post(url).header("User-Agent", ua).header("Accept-Encoding", "gzip");
            req = req.header("X-GitHub-Api-Version", API_VERSION).header("Content-Type", "application/json");
            if let Some(b) = &bearer {
                req = req.header("Authorization", b.as_str());
            }
            req.send(body.as_bytes())
        } else {
            let mut req = self.agent.get(url).header("User-Agent", ua).header("Accept-Encoding", "gzip");
            req = req.header("X-GitHub-Api-Version", API_VERSION).header("Accept", "application/vnd.github+json");
            if let Some(b) = &bearer {
                req = req.header("Authorization", b.as_str());
            }
            if let Some(e) = etag {
                req = req.header("If-None-Match", e);
            }
            req.call()
        };
        let mut resp = result.map_err(|_| Fallback(Reason::Http(0)))?;
        let header = |name: &str| resp.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
        let etag = header("etag");
        let link_next = header("link").and_then(|l| parse_link_next(&l));
        let rl_remaining = header("x-ratelimit-remaining").and_then(|v| v.trim().parse().ok());
        let retry_after = header("retry-after").and_then(|v| v.trim().parse().ok());
        let status = resp.status().as_u16();
        let json = header("content-type").is_some_and(|ct| super::sanitize::is_json_content_type(&ct));
        let body = resp.body_mut().read_to_string().map_err(|_| Fallback(Reason::Http(0)))?;
        // gh reads every JSON body through go-gh's control-character sanitizer; so do we (parity).
        let body = if json { super::sanitize::sanitize_json(&body) } else { body };
        self.rate.record(rl_remaining, retry_after);
        LAST.record(rl_remaining, retry_after);
        Ok(Raw { status, etag, link_next, rl_remaining, retry_after, body })
    }
}

/// The `rel="next"` target of a `Link` header, if any.
fn parse_link_next(link: &str) -> Option<String> {
    link.split(',').find_map(|part| {
        let (url, params) = part.split_once(';')?;
        let is_next = params.split(';').any(|p| {
            let p = p.trim().replace(' ', "");
            p == "rel=\"next\"" || p == "rel=next"
        });
        let url = url.trim().strip_prefix('<')?.strip_suffix('>')?;
        is_next.then(|| url.to_string())
    })
}

fn parse_json(body: &str) -> Res<Value> {
    if body.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(body).map_err(|_| Fallback(Reason::Parse))
}

impl Transport for UreqTransport {
    /// POST `/graphql`. Returns the `data` object. A response with `errors` (even with partial data), or without
    /// `data`, is `Parse`, so gh prints its own message; a `RATE_LIMITED` error is `Http(429)`.
    fn graphql(&self, query: &str, vars: &Value) -> Res<Value> {
        let payload = serde_json::json!({ "query": query, "variables": vars }).to_string();
        let raw = self.exec(&self.url("/graphql"), None, Some(&payload), true)?;
        if !(200..300).contains(&raw.status) {
            return Err(Fallback(Reason::Http(raw.status)));
        }
        let mut v = parse_json(&raw.body)?;
        if let Some(errors) = v.get("errors") {
            // A primary rate limit is HTTP 200 with `errors[].type == "RATE_LIMITED"`: say so (429), so a watch
            // waits instead of counting a parse failure.
            let limited = errors.as_array().is_some_and(|a| a.iter().any(|e| e.get("type").and_then(Value::as_str) == Some("RATE_LIMITED")));
            return Err(Fallback(if limited { Reason::Http(429) } else { Reason::Parse }));
        }
        match v.get_mut("data").map(Value::take) {
            Some(d) if !d.is_null() => Ok(d),
            _ => Err(Fallback(Reason::Parse)),
        }
    }

    /// GET with `If-None-Match` when an etag is given. 304 returns `status: 304` with a null body and the etag
    /// (the one sent, if the server did not repeat it).
    fn rest(&self, path: &str, etag: Option<&str>) -> Res<RestResp> {
        let raw = self.exec(&self.url(path), etag, None, true)?;
        match raw.status {
            304 => Ok(RestResp {
                status: 304,
                etag: raw.etag.or_else(|| etag.map(str::to_string)),
                body: Value::Null,
                link_next: raw.link_next,
                rl_remaining: raw.rl_remaining,
                retry_after: raw.retry_after,
            }),
            s if (200..300).contains(&s) => Ok(RestResp {
                status: s,
                etag: raw.etag,
                body: parse_json(&raw.body)?,
                link_next: raw.link_next,
                rl_remaining: raw.rl_remaining,
                retry_after: raw.retry_after,
            }),
            s => Err(Fallback(Reason::Http(s))),
        }
    }

    /// GET and follow `Link: rel="next"` literally until `max_items` items are collected (the result is cut to
    /// `max_items`). A page is either a JSON array, or an object with exactly one array field (`workflow_runs`,
    /// `jobs`, ...); anything else is `Parse`. A next link that does not start with our base URL is `Parse`: the
    /// token is never sent to another host. The caller puts `per_page` in `path`.
    fn rest_paged(&self, path: &str, max_items: usize) -> Res<Vec<Value>> {
        let mut items: Vec<Value> = Vec::new();
        let mut url = self.url(path);
        while items.len() < max_items {
            let raw = self.exec(&url, None, None, true)?;
            if !(200..300).contains(&raw.status) {
                return Err(Fallback(Reason::Http(raw.status)));
            }
            items.extend(page_items(parse_json(&raw.body)?)?);
            match raw.link_next {
                Some(next) if next.starts_with(&format!("{}/", self.base)) => url = next,
                Some(_) => return Err(Fallback(Reason::Parse)),
                None => break,
            }
        }
        items.truncate(max_items);
        Ok(items)
    }
}

fn page_items(v: Value) -> Res<Vec<Value>> {
    match v {
        Value::Array(a) => Ok(a),
        Value::Object(o) => {
            let mut arrays = o.into_iter().filter_map(|(_, v)| if let Value::Array(a) = v { Some(a) } else { None });
            match (arrays.next(), arrays.next()) {
                (Some(a), None) => Ok(a),
                _ => Err(Fallback(Reason::Parse)),
            }
        }
        _ => Err(Fallback(Reason::Parse)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    const FAKE_TOKEN: &str = "ghp_fake_token_for_tests_0123456789";

    #[derive(Clone, Debug)]
    struct Req {
        method: String,
        path: String,
        headers: Vec<(String, String)>,
        body: String,
    }
    impl Req {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
        }
    }

    struct Resp {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }
    fn resp(status: u16, body: &str) -> Resp {
        Resp { status, headers: vec![("Content-Type".into(), "application/json".into())], body: body.as_bytes().to_vec() }
    }
    impl Resp {
        fn with(mut self, k: &str, v: &str) -> Self {
            self.headers.push((k.into(), v.into()));
            self
        }
    }

    /// A one-thread HTTP/1.1 server on loopback. Every connection is closed after one response, and the handler sees
    /// the parsed request and the server's base URL. Returns the base URL and the log of requests.
    fn serve(handler: impl Fn(&Req, &str) -> Resp + Send + 'static) -> (String, Arc<Mutex<Vec<Req>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let log = Arc::new(Mutex::new(Vec::new()));
        let (log2, base2) = (log.clone(), base.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                let mut parts = line.split_whitespace();
                let (method, path) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
                let mut headers = Vec::new();
                loop {
                    let mut h = String::new();
                    reader.read_line(&mut h).unwrap();
                    let h = h.trim_end();
                    if h.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':') {
                        headers.push((k.trim().to_string(), v.trim().to_string()));
                    }
                }
                let len = headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                    .and_then(|(_, v)| v.parse::<usize>().ok())
                    .unwrap_or(0);
                let mut body = vec![0u8; len];
                reader.read_exact(&mut body).unwrap();
                let req = Req { method, path, headers, body: String::from_utf8_lossy(&body).into_owned() };
                log2.lock().unwrap().push(req.clone());
                let r = handler(&req, &base2);
                let mut out = format!("HTTP/1.1 {} X\r\nConnection: close\r\nContent-Length: {}\r\n", r.status, r.body.len());
                for (k, v) in &r.headers {
                    out.push_str(&format!("{k}: {v}\r\n"));
                }
                out.push_str("\r\n");
                let _ = stream.write_all(out.as_bytes());
                let _ = stream.write_all(&r.body);
                let _ = stream.flush();
            }
        });
        (base, log)
    }

    fn transport(base: &str) -> UreqTransport {
        UreqTransport::with_base(Box::new(|| Ok(FAKE_TOKEN.to_string())), base)
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 == 1 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }

    /// A valid gzip stream holding `data` in one stored deflate block (no compressor needed).
    fn gzip_stored(data: &[u8]) -> Vec<u8> {
        let n = u16::try_from(data.len()).unwrap();
        let mut v = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3, 1];
        v.extend_from_slice(&n.to_le_bytes());
        v.extend_from_slice(&(!n).to_le_bytes());
        v.extend_from_slice(data);
        v.extend_from_slice(&crc32(data).to_le_bytes());
        v.extend_from_slice(&(data.len() as u32).to_le_bytes());
        v
    }

    #[test]
    fn graphql_posts_the_query_and_returns_data_with_the_expected_headers() {
        let (base, log) = serve(|_, _| resp(200, r#"{"data":{"viewer":{"login":"octo"}}}"#));
        let t = transport(&base);
        let data = t.graphql("query { viewer { login } }", &serde_json::json!({"n": 3})).unwrap();
        assert_eq!(data["viewer"]["login"], "octo");
        let reqs = log.lock().unwrap();
        let r = &reqs[0];
        assert_eq!((r.method.as_str(), r.path.as_str()), ("POST", "/graphql"));
        let sent: Value = serde_json::from_str(&r.body).unwrap();
        assert_eq!(sent["query"], "query { viewer { login } }");
        assert_eq!(sent["variables"]["n"], 3);
        assert_eq!(r.header("authorization"), Some(format!("Bearer {FAKE_TOKEN}").as_str()));
        assert_eq!(r.header("user-agent"), Some(concat!("gh-live/", env!("CARGO_PKG_VERSION"))));
        assert_eq!(r.header("accept-encoding"), Some("gzip"));
        assert_eq!(r.header("x-github-api-version"), Some("2022-11-28"));
        assert_eq!(r.header("content-type"), Some("application/json"));
    }

    #[test]
    fn graphql_errors_or_missing_data_fall_back_to_parse() {
        let (base, _) = serve(|req, _| match req.body.contains("partial") {
            true => resp(200, r#"{"data":{"a":1},"errors":[{"message":"x"}]}"#),
            false => resp(200, r#"{"data":null}"#),
        });
        let t = transport(&base);
        assert_eq!(t.graphql("partial", &Value::Null).unwrap_err().0, Reason::Parse);
        assert_eq!(t.graphql("nodata", &Value::Null).unwrap_err().0, Reason::Parse);
    }

    #[test]
    fn rest_sends_accept_and_if_none_match_and_parses_the_body() {
        let (base, log) = serve(|_, _| resp(200, r#"{"id":7}"#).with("ETag", "W/\"abc\"").with("X-RateLimit-Remaining", "4321"));
        let t = transport(&base);
        let r = t.rest("/repos/o/r/actions/runs/7", Some("W/\"old\"")).unwrap();
        assert_eq!((r.status, r.body["id"].as_u64()), (200, Some(7)));
        assert_eq!(r.etag.as_deref(), Some("W/\"abc\""));
        assert_eq!(r.rl_remaining, Some(4321));
        assert_eq!(r.retry_after, None);
        let reqs = log.lock().unwrap();
        assert_eq!(reqs[0].method, "GET");
        assert_eq!(reqs[0].header("accept"), Some("application/vnd.github+json"));
        assert_eq!(reqs[0].header("if-none-match"), Some("W/\"old\""));
        assert_eq!(t.rate(), RateInfo { remaining: 4321, retry_after: 0 });
    }

    #[test]
    fn json_bodies_are_read_through_gh_s_control_character_sanitizer() {
        // regression: parity run, `gh issue list -R jqlang/jq --json body` prints `^@` for the API's `\\u0000` text
        let (base, _) = serve(|_, _| resp(200, r#"{"a":"x\u001by","b":"\\u0000"}"#));
        let t = transport(&base);
        let r = t.rest("/x", None).unwrap();
        assert_eq!((r.body["a"].as_str(), r.body["b"].as_str()), (Some("x^[y"), Some("\\^@")));
        let (base, _) = serve(|_, _| Resp { status: 200, headers: vec![("Content-Type".into(), "text/plain".into())], body: br#""\u001b""#.to_vec() });
        assert_eq!(transport(&base).rest("/x", None).unwrap().body.as_str(), Some("\u{1b}"));
    }

    #[test]
    fn rest_returns_304_with_a_null_body_and_the_etag() {
        let (base, _) = serve(|_, _| resp(304, "").with("ETag", "\"v2\""));
        let t = transport(&base);
        let r = t.rest("/repos/o/r/actions/runs", Some("\"v1\"")).unwrap();
        assert_eq!((r.status, r.body.is_null()), (304, true));
        assert_eq!(r.etag.as_deref(), Some("\"v2\""));
        // a server that does not repeat the etag: keep the one we sent
        let (base, _) = serve(|_, _| resp(304, ""));
        let r = transport(&base).rest("/x", Some("\"v1\"")).unwrap();
        assert_eq!(r.etag.as_deref(), Some("\"v1\""));
    }

    #[test]
    fn every_non_2xx_maps_to_http_code_with_rate_info_captured() {
        for code in [301u16, 401, 403, 404, 422, 429, 500, 502, 503] {
            let (base, _) =
                serve(move |_, _| resp(code, r#"{"message":"nope"}"#).with("Retry-After", "17").with("X-RateLimit-Remaining", "0"));
            let t = transport(&base);
            assert_eq!(t.rest("/x", None).unwrap_err().0, Reason::Http(code), "rest {code}");
            assert_eq!(t.graphql("q", &Value::Null).unwrap_err().0, Reason::Http(code), "graphql {code}");
            assert_eq!(t.rest_paged("/x", 10).unwrap_err().0, Reason::Http(code), "paged {code}");
            assert_eq!(t.rate(), RateInfo { remaining: 0, retry_after: 17 }, "rate {code}");
        }
        // a later success clears retry-after
        let (base, _) = serve(|_, _| resp(200, "{}").with("X-RateLimit-Remaining", "10"));
        let t = transport(&base);
        t.rest("/x", None).unwrap();
        assert_eq!(t.rate(), RateInfo { remaining: 10, retry_after: 0 });
    }

    #[test]
    fn a_graphql_rate_limit_is_429_and_other_errors_are_parse() {
        let (base, _) = serve(|_, _| resp(200, r#"{"data":null,"errors":[{"type":"RATE_LIMITED","message":"API rate limit exceeded"}]}"#));
        assert_eq!(transport(&base).graphql("q", &Value::Null).unwrap_err().0, Reason::Http(429));
        let (base, _) = serve(|_, _| resp(200, r#"{"data":{"x":1},"errors":[{"type":"NOT_FOUND","message":"nope"}]}"#));
        assert_eq!(transport(&base).graphql("q", &Value::Null).unwrap_err().0, Reason::Parse);
    }

    #[test]
    fn malformed_json_is_parse() {
        let (base, _) = serve(|_, _| resp(200, "<html>not json"));
        let t = transport(&base);
        assert_eq!(t.rest("/x", None).unwrap_err().0, Reason::Parse);
        assert_eq!(t.graphql("q", &Value::Null).unwrap_err().0, Reason::Parse);
    }

    #[test]
    fn an_unreachable_server_is_http_0_not_a_panic() {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port(); // freed again at once
        let t = transport(&format!("http://127.0.0.1:{port}"));
        assert_eq!(t.rest("/x", None).unwrap_err().0, Reason::Http(0));
    }

    #[test]
    fn redirects_are_not_followed_so_the_token_stays_home() {
        let (base, log) = serve(|_, _| resp(301, "").with("Location", "http://127.0.0.1:9/elsewhere"));
        let t = transport(&base);
        assert_eq!(t.rest("/repos/old/name", None).unwrap_err().0, Reason::Http(301));
        assert_eq!(log.lock().unwrap().len(), 1);
    }

    #[test]
    fn gzip_bodies_are_decoded() {
        let json = r#"{"workflow_runs":[{"id":1},{"id":2}],"total_count":2}"#;
        let gz = gzip_stored(json.as_bytes());
        let (base, log) = serve(move |_, _| Resp {
            status: 200,
            headers: vec![("Content-Type".into(), "application/json".into()), ("Content-Encoding".into(), "gzip".into())],
            body: gz.clone(),
        });
        let t = transport(&base);
        let r = t.rest("/repos/o/r/actions/runs", None).unwrap();
        assert_eq!(r.body["workflow_runs"][1]["id"], 2);
        assert!(log.lock().unwrap()[0].header("accept-encoding").unwrap().contains("gzip"));
        // and through the paged path (an object with one array field)
        assert_eq!(t.rest_paged("/repos/o/r/actions/runs", 10).unwrap().len(), 2);
    }

    /// Fake `/items` listing: 3 items per page, 3 pages, with `Link: rel=next` pointing at the next page.
    fn paged_server() -> (String, Arc<Mutex<Vec<Req>>>) {
        serve(|req, base| {
            let page: usize = req.path.split(['?', '&']).find_map(|q| q.strip_prefix("page=")).and_then(|p| p.parse().ok()).unwrap_or(1);
            let items: Vec<Value> = (0..3).map(|i| serde_json::json!({"n": (page - 1) * 3 + i})).collect();
            let mut r = resp(200, &Value::Array(items).to_string());
            if page < 3 {
                r = r.with(
                    "Link",
                    &format!("<{base}/items?per_page=3&page={}>; rel=\"next\", <{base}/items?page=3>; rel=\"last\"", page + 1),
                );
            }
            r
        })
    }

    #[test]
    fn rest_paged_follows_link_next_until_the_end() {
        let (base, log) = paged_server();
        let items = transport(&base).rest_paged("/items?per_page=3", 100).unwrap();
        let ns: Vec<u64> = items.iter().map(|v| v["n"].as_u64().unwrap()).collect();
        assert_eq!(ns, (0..9).collect::<Vec<_>>());
        let paths: Vec<String> = log.lock().unwrap().iter().map(|r| r.path.clone()).collect();
        assert_eq!(paths, ["/items?per_page=3", "/items?per_page=3&page=2", "/items?per_page=3&page=3"]);
    }

    #[test]
    fn rest_paged_stops_at_max_items_without_fetching_more_pages() {
        let (base, log) = paged_server();
        let items = transport(&base).rest_paged("/items", 4).unwrap();
        assert_eq!(items.len(), 4);
        assert_eq!(log.lock().unwrap().len(), 2, "4 items need pages 1 and 2 only");
        let (base, log) = paged_server();
        assert_eq!(transport(&base).rest_paged("/items", 3).unwrap().len(), 3);
        assert_eq!(log.lock().unwrap().len(), 1);
    }

    #[test]
    fn rest_paged_refuses_a_next_link_to_another_host() {
        let (base, log) = serve(|_, _| resp(200, "[1]").with("Link", "<https://evil.example/steal>; rel=\"next\""));
        assert_eq!(transport(&base).rest_paged("/items", 100).unwrap_err().0, Reason::Parse);
        assert_eq!(log.lock().unwrap().len(), 1);
    }

    #[test]
    fn rest_paged_refuses_a_next_link_that_only_starts_like_the_base() {
        // The base is a prefix of these, but the host differs: a longer port, a longer host, userinfo.
        for suffix in ["5/x", ".evil.example/x", "@evil.example/x", "evil/x"] {
            let (base, log) = serve(move |_, base| resp(200, "[1]").with("Link", &format!("<{base}{suffix}>; rel=\"next\"")));
            assert_eq!(transport(&base).rest_paged("/items", 100).unwrap_err().0, Reason::Parse, "{suffix}");
            assert_eq!(log.lock().unwrap().len(), 1, "{suffix}");
        }
    }

    #[test]
    fn rest_paged_rejects_bodies_that_are_not_item_lists() {
        let (base, _) = serve(|_, _| resp(200, r#"{"a":[1],"b":[2]}"#));
        assert_eq!(transport(&base).rest_paged("/x", 10).unwrap_err().0, Reason::Parse);
        let (base, _) = serve(|_, _| resp(200, r#"{"a":1}"#));
        assert_eq!(transport(&base).rest_paged("/x", 10).unwrap_err().0, Reason::Parse);
    }

    #[test]
    fn link_header_parsing() {
        let two = r#"<https://a/b?page=2>; rel="next", <https://a/b?page=9>; rel="last""#;
        assert_eq!(parse_link_next(two).as_deref(), Some("https://a/b?page=2"));
        let rev = r#"<https://a/b?page=1>; rel="prev", <https://a/b?page=3>; rel="next""#;
        assert_eq!(parse_link_next(rev).as_deref(), Some("https://a/b?page=3"));
        assert_eq!(parse_link_next(r#"<https://a/b?page=1>; rel="prev""#), None);
        assert_eq!(parse_link_next(""), None);
    }

    #[test]
    fn the_token_is_fetched_lazily_once_and_a_failing_token_fn_means_fallback() {
        let calls = Arc::new(AtomicUsize::new(0));
        let c2 = calls.clone();
        let (base, _) = serve(|_, _| resp(200, "{}"));
        let t = UreqTransport::with_base(
            Box::new(move || {
                c2.fetch_add(1, Ordering::SeqCst);
                Ok(FAKE_TOKEN.into())
            }),
            &base,
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0, "construction must not fetch the token");
        t.rest("/a", None).unwrap();
        t.rest("/b", None).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let t = UreqTransport::with_base(Box::new(|| Err(Fallback(Reason::NoToken))), &base);
        assert_eq!(t.rest("/a", None).unwrap_err().0, Reason::NoToken);
    }

    #[test]
    fn nothing_prints_the_token() {
        let t = Token::new(FAKE_TOKEN);
        assert_eq!(format!("{t:?}"), "<redacted>");
        assert_eq!(format!("{t}"), "<redacted>");
        assert_eq!(format!("{:?}", Some(&t)), "Some(<redacted>)");
        let (base, _) = serve(|_, _| resp(404, r#"{"message":"Not Found"}"#));
        let tr = transport(&base);
        let err = tr.rest("/x", None).unwrap_err();
        let shown = format!("{tr:?} {err:?} {} {:?}", err.0, tr.rate());
        assert!(!shown.contains(FAKE_TOKEN) && shown.contains("<redacted>"), "{shown}");
    }

    #[test]
    fn base_override_is_honoured_only_for_loopback_http() {
        assert_eq!(pick_base(None), "https://api.github.com");
        assert_eq!(pick_base(Some("http://127.0.0.1:8080/")), "http://127.0.0.1:8080");
        assert_eq!(pick_base(Some("http://127.0.0.1")), "http://127.0.0.1");
        assert_eq!(pick_base(Some("https://evil.example")), "https://api.github.com");
        assert_eq!(pick_base(Some("http://localhost:1")), "https://api.github.com");
        assert_eq!(pick_base(Some("http://127.0.0.1.evil.example")), "https://api.github.com");
        // The authority decides the host: userinfo makes everything before the '@' a username.
        for evil in [
            "http://127.0.0.1:1@localhost:18931", "http://127.0.0.1:80@evil.example/", "http://127.0.0.1@evil.example",
            "http://127.0.0.1:@evil.example", "http://127.0.0.1:x", "http://127.0.0.1:1:2", "http://127.0.0.1?@evil.example",
        ] {
            assert_eq!(pick_base(Some(evil)), "https://api.github.com", "{evil}");
        }
        assert_eq!(pick_base(Some("http://127.0.0.1:8080/api/")), "http://127.0.0.1:8080/api");
    }

    #[test]
    fn token_resolution_order_and_trimming() {
        fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
            move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
        }
        let tok = |e: &dyn Fn(&str) -> Option<String>, gh| resolve_token(e, gh).map(|t| t.expose().to_string());
        assert_eq!(tok(&env(&[("GH_TOKEN", " a \n"), ("GITHUB_TOKEN", "b")]), None).unwrap(), "a");
        assert_eq!(tok(&env(&[("GH_TOKEN", ""), ("GITHUB_TOKEN", "b")]), None).unwrap(), "b");
        assert_eq!(tok(&env(&[]), None).unwrap_err().0, Reason::NoToken);
        assert_eq!(tok(&env(&[]), Some(std::path::Path::new("/definitely/not/here"))).unwrap_err().0, Reason::NoToken);
    }

    #[cfg(unix)]
    #[test]
    fn token_resolution_runs_gh_auth_token_and_trims() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("gh-live-http-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ok = dir.join("gh-ok");
        std::fs::write(&ok, "#!/bin/sh\n[ \"$1 $2 $3 $4\" = \"auth token --hostname github.com\" ] || exit 9\necho '  ghp_from_gh_cli  '\n").unwrap();
        let bad = dir.join("gh-bad");
        std::fs::write(&bad, "#!/bin/sh\necho 'secret on stderr' >&2\nexit 1\n").unwrap();
        let empty = dir.join("gh-empty");
        std::fs::write(&empty, "#!/bin/sh\necho\n").unwrap();
        for p in [&ok, &bad, &empty] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let none = |_: &str| None;
        assert_eq!(resolve_token(&none, Some(&ok)).unwrap().expose(), "ghp_from_gh_cli");
        assert_eq!(resolve_token(&none, Some(&bad)).unwrap_err().0, Reason::NoToken);
        assert_eq!(resolve_token(&none, Some(&empty)).unwrap_err().0, Reason::NoToken);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The first real HTTPS request of the process must not panic with "No CryptoProvider". One unauthenticated
    /// GET of https://api.github.com/zen (no token is fetched or sent). Skipped when offline: set
    /// `GH_LIVE_OFFLINE=1`, or a connect failure (`Http(0)`) skips it with a note. Any HTTP status counts as success
    /// here, since a response at all proves TLS worked (a rate-limited 403 is still a response).
    #[test]
    fn https_smoke_test_has_a_crypto_provider() {
        if std::env::var_os("GH_LIVE_OFFLINE").is_some() {
            eprintln!("skipped: GH_LIVE_OFFLINE is set");
            return;
        }
        let t = UreqTransport::with_base(Box::new(|| panic!("the smoke test is unauthenticated")), API_BASE);
        match t.exec("https://api.github.com/zen", None, None, false) {
            Ok(raw) => assert!(raw.status > 0 && !raw.body.is_empty(), "status {} body {:?}", raw.status, raw.body),
            Err(Fallback(Reason::Http(0))) => eprintln!("skipped: api.github.com is not reachable"),
            Err(other) => panic!("unexpected {other:?}"),
        }
    }
}
