# gh-live 0.5.0: gh-compatible fast commands. Final implementation spec

Status: final. Read-only research is finished; implementers follow this document. It starts from the "minimal-hybrid" design (judge winner, 2 of 3 votes). It grafts the best ideas from "client-cache" and "hub-cache" and resolves every disagreement in section 1.3.

**Corrections to this spec (these override anything below):**
1. `fast_owner(owner)` does NOT gate serving. One-shot commands are served for any github.com repo the user's token can read (the token decides access; the graduation gate decides the output format). `fast_owner` only decides whether a watch/follow subscribes to the hub stream (the owner has a GitHub App in `config.json` `apps[].owner`, case-insensitive) or runs PollOnly with gh's own intervals. Wherever the text says "other owner means passthrough", read "other owner means PollOnly for watches".
2. Hub changes in section 5 are implemented and tested locally, but NOT deployed: deploying to hooks.snomiao.dev needs the owner's go-ahead. The CLI must work against the hub as deployed today.
3. Never print, log, fixture or paste the stream key, the webhook secret or any GitHub token (including in test output).
4. The version stays 0.4.0 in this work; releasing 0.5.0 is the owner's call.

---

## 1. Decision summary

### 1.1 What ships in 0.5.0

1. A dispatcher at the very top of `main()`, before clap, config, tokio and `js_fallback`. It decides: serve the command, exec real gh, or fall through to the native gh-live commands.
2. Eight commands served from a live fetch (no cache, so they cannot go stale):
   - `pr list`, `pr view`, `pr checks`
   - `issue list`, `issue view`
   - `run list`, `run view`, `run watch`

   Each makes the fewest round trips, using one GraphQL call or parallel REST calls, with exact gh output shapes (tab text and `--json`). Everything else execs real gh with the original argv.
3. Three ways to reach it:
   - direct: `gh-live pr list ...`
   - gh extension: `gh live pr list ...` (`GH_EXTENSION=1`)
   - shim: `gh-live shim install` creates a `gh` symlink earlier in PATH so plain `gh pr list` is fast. gh cannot be shadowed by an extension or alias (verified), so the shim is the only way.
4. `--follow` on `pr list`, `issue list` and `run list`. `run watch`, plus `pr checks --watch` once the checks text gate has passed (see 1.4). Both use the exact snapshot+stream algorithm in section 2.
5. Small additive hub changes (section 5): `epoch` in `hello`, and an opt-in `touch` event kind. The CLI must work against an un-upgraded hub by feature-detecting.
6. `ureq 3` (no default features, ring only) as the single new dependency, with a size gate of 2.2 MB and an aws-lc gate.
7. A parity harness and golden fixtures. They decide which output formats are "graduated" (served by default) and which stay "experimental" (passthrough unless `GH_LIVE_EXPERIMENTAL=1`).

### 1.2 Deferred, with extension points

| Item | Version | Extension point |
|---|---|---|
| `-q/--jq` served (strict subset or embedded jaq) | 0.5.1 / 0.6 | `render/jq.rs` stub returns `Unsupported`, so the command passes through. |
| Local hub-validated cache (client-cache design) | 0.6 | `cache::Store` trait with a `NoStore` impl wired in 0.5.0. Rules are in section 9. |
| No-arg and branch-argument `pr view` / `pr checks` | 0.5.1 | `repo.rs` already reads HEAD. The gate `NoArgPr` is off by default. |
| `-A/-l/-a/-S` on PR list, `-l/-S` on issue list, `-s merged/all/closed` | 0.5.1, after parity | gh uses search for these. Parser marks them `Passthrough(NeedsSearch)`. |
| TTY output (tables, colors, relative times) | 0.6 | TTY always passes through in 0.5.0. |
| `check_run` / `workflow_job` subscriptions, event-driven per-check watch | 0.6 | Needs an owner edit in both app settings pages. 10 s pending-poll covers it until then. |
| Hub REST API with installation tokens ("no user token" tier) | 0.7, optional | Not core. Not built. |
| Local daemon (about 10 ms reads) | later | Cache layout will be daemon-ready. |
| Ring size 1000 to 5000 | only if `gap` is observed to be common | One constant (KEEP). |

### 1.3 Disagreements resolved

| Question | Resolution | Reason |
|---|---|---|
| Base design | minimal-hybrid | It cannot go stale (one-shot commands are live), needs no hub change to work, and passthrough on doubt is safe. client-cache silently diverges, and hub-cache needs a large production API. |
| Make the hub the data source (hub-cache)? | No | A hub outage or cold miss gives no speed-up. It adds a read-everything credential, installation-token quota and DO CPU per webhook, and it extends poorly to "all gh commands". Optional 0.7 tier only. |
| Local cache in 0.5.0? | No (0.6) | It is where silent staleness comes from (judge 1, 3). The 0.5.0 speed-up comes from fewer round trips: `pr checks` 4 calls to 1, `run view` 5 to 2 waves, `run list` 2 to 1, `pr view` text 2 to 1. |
| Events patch state, or only wake? | Only wake | Webhooks are lossy, at-least-once and unordered. Snapshot-vs-snapshot diffing makes duplicates and gaps harmless. |
| Empty diff after a wake (GitHub replica lag) | Settling retry (graft from hub-cache) | An event can arrive before GitHub's read side reflects it. See 2.6. |
| `pr checks` text row order | Passthrough until the golden gate passes (judges 1, 3). Port gh's own comparator, never compare sorted rows | The parity script compares exact bytes. `--json` is served in 0.5.0 because it uses API order. |
| `-q/--jq` | Passthrough in 0.5.0 | Byte parity with gojq is unproven (null prints an empty line, key order). A strict subset evaluator is allowed in 0.5.1 only with a golden corpus. |
| `--json` when stdout is a TTY | Passthrough | gh pretty-prints and colors JSON on a TTY. |
| `-A/-l/-a` served via GraphQL args (judge 3) | Deferred to 0.5.1 | gh itself switches to search for PR `-A`, `-l`, merged and `-S` (and issue `-l`, `-S`). Search results and ordering must be proven equal first. GraphQL `pullRequests` has no author filter. |
| No-arg and branch `pr view/checks` (judge 3) | Deferred to 0.5.1 behind the `NoArgPr` gate | gh resolves branches with upstream and push-remote config. We serve it only after a parity matrix, and only for exactly one PR match. |
| Exit code on Ctrl-C in compat commands | 2 (gh parity). Native gh-live commands keep 130 | Drop-in scripts check gh's code. |
| Hub `repos` first-frame filter | Not added | Repo filtering is client-side (the existing `Filter::matches`). The worker ignores unknown first-frame fields, but a server-side filter is not needed. |
| `touch` event | Opt-in only (`"touch":true` in the first frame) | Agents using `watch`/`tail`/MCP must not wake on edits. |
| Block reprint in `pr checks --watch` | Print on change only, plus the first and last block (a documented deviation from gh) | Less noise. Flag it in the README. A consumer counting blocks is an accepted risk. |
| ureq `gzip` | Enabled | Measured +250 KB total. GitHub responses are 3-5x smaller on the wire. |

### 1.4 The graduation gate (the mechanism that keeps "never wrong output")

`compat/gate.rs` holds `pub const GRADUATED: &[Feature]`. A feature not listed is "experimental": it is served only when `GH_LIVE_EXPERIMENTAL=1`, and otherwise passes through. The parity script sets that variable. A feature is added to `GRADUATED` only in a PR that attaches a green parity report: at least 20 distinct cases per feature on snomiao/otoji, snomiao/agent-yes and one snolab repo, with exact stdout and exit-code equality (relative times injected via `GH_LIVE_NOW`).

Features:
```
PrListText, PrListJson, IssueListText, IssueListJson, RunListText, RunListJson,
PrViewJson, IssueViewJson, RunViewJson,
PrViewText, IssueViewText, RunViewText, RunWatch, PrChecksJson,
PrChecksText, PrChecksWatch, NoArgPr, JqSubset, FollowText, FollowJson
```
Intended 0.5.0 graduates, if parity passes at release time:
- `PrListText`, `PrListJson`, `IssueListText`, `IssueListJson`
- `RunListText`, `RunListJson`
- `PrViewJson`, `IssueViewJson`, `RunViewJson`, `PrChecksJson`

The rest graduate in 0.5.x as goldens go green. Each gate is independent, so a parity failure shrinks the served set. Never patch around a failure.

---

## 2. Architecture and the exact snapshot+stream algorithm

### 2.1 Dispatch pipeline (pure and cheap first; passthrough overhead under 5 ms)

`main()` calls `compat::try_dispatch(std::env::args_os()) -> Option<i32>`. `Some(code)` means exit with it. `None` means continue to the existing clap/tokio path.

1. Mode detection:
   - Shim mode: `argv[0]` file stem equals `gh` (case-insensitive, `.exe` ignored). All commands go to compat. Native gh-live names are not active in shim mode, so `gh status` is real gh.
   - Extension mode: env `GH_EXTENSION=1`. argv is as given after `gh live`.
   - Direct mode: otherwise.
2. In extension and direct mode, the first non-flag token decides:
   - `pr`, `issue`, `run`: go to compat.
   - A native name (`tail`, `watch`, `wait`, `list`, `status`, `setup`, `shim`, `help`, `--help`, `-h`, `--version`, `-V`, `--url`, `--state`, `--key`): return `None` (clap). In extension mode a native name wins over a real-gh command of the same name (for example `gh live status` is the hub status). Document this.
   - Anything else is `external_subcommand`, which passes through to real gh. In clap this is `#[command(external_subcommand)] External(Vec<OsString>)`.
3. Kill switches: `GH_LIVE_DISABLE=1` (alias `GH_LIVE_FAST=0`) means exec gh immediately. `GH_LIVE_TRACE=1` prints the route decision and reason to stderr (the key is redacted; the token is never printed).
4. Classification, in this order (the first failure returns `Passthrough(reason)`):
   1. Command and subcommand are in the table, and argv parses with the strict per-command flag table (section 4). Unknown flag, unknown field, or a leading global flag other than `-R/--repo` means passthrough.
   2. stdout is not a TTY (`std::io::IsTerminal`), and `GH_FORCE_TTY` and `CLICOLOR_FORCE` are unset.
   3. No `-w/--web`, no `-t/--template`, and no `-q/--jq` (until `JqSubset` is graduated).
   4. `GH_HOST` is unset or equals `github.com`.
   5. Repo resolution (`repo.rs`): `-R/--repo`, then `GH_REPO`, then `.git/config` (section 3). Failure or ambiguity means passthrough. Host must be github.com.
   6. `fast_owner(owner)` (reads `config.json`; no config or no apps means false).
   7. The feature gate (`gate::allowed(feature)`).
   8. Token (`GH_TOKEN`, `GITHUB_TOKEN`, else `<real gh> auth token`, lazily, only when a fetch is needed). Failure means passthrough.
5. Serve: build an `Invocation`, run the command, and buffer all output in memory. Print and return the exit code only at the end. Any `Err(Fallback(_))` before the first byte is printed means `exec_real_gh(original argv)`. Every non-2xx HTTP status (401, 403, 404, 429, 5xx), parse failure, or unexpected shape is a `Fallback`, so gh prints its canonical message and code.
6. Empty-result rule: in text mode, an empty list means passthrough. gh prints its own "no open pull requests" style message, and we do not guess its stderr text. Empty `--json` is served as `[]`.
7. Real-gh location (`realgh.rs`): `$GH_PATH` (set by gh for extensions), then `$GH_LIVE_REAL_GH`, then the first `gh` on PATH whose canonical path differs from `current_exe()` canonical. On unix use `CommandExt::exec` (preserves TTY, signals, exit code). On Windows spawn, wait and exit with the child's code. Set `GH_LIVE_ACTIVE=1` in the child env. If the resolved target equals ourselves, print "gh-live: cannot find real gh" to stderr and exit 1 (never loop).

### 2.2 One-shot commands (live fetch, no staleness)

There is no cache. `fetch` runs against `&dyn Transport`. Independent calls run in parallel via `std::thread::scope` (for example `run view`: wave 1 = run + jobs in parallel, wave 2 = annotations for failed jobs only, text mode). One shared `ureq::Agent` gives keep-alive. First HTTPS use calls `rustls::crypto::ring::default_provider().install_default().ok()` once at startup of the HTTP layer (verified: ureq with `rustls-no-provider` panics otherwise).

### 2.3 Watch and follow: the snapshot+stream algorithm

Used by `--follow` (pr list, issue list, run list), `run watch`, and `pr checks --watch`. It is implemented once in `live/join.rs`.

Definitions:
- `Item` is the unit of change: PR or issue number, or run databaseId.
- A snapshot is a map `key -> Item` produced by the command's `fetch`.
- `render_row(item)` and `canon(item)` give the text row and the canonical JSON.
- `WakeMsg` is one of `Event{seq, ev}`, `Hello{first,last,more,epoch?}`, `Closed`, `Tick`.

Steps:

1. **Eligibility.** If `fast_owner(owner)` is false or there is no key, set `mode = PollOnly` and skip to step 4 without a stream. (PollOnly uses gh's own intervals.)
2. **Subscribe first.** Open the stream (existing `hubstream::session`, current-thread tokio runtime built inside the watch command; the one-shot path stays sync) with `since = NOW`, `all = true`, `touch = true` (a hub without touch support ignores the field), and the key in `auth`. Wait for `Hello` within 1.5 s: `cursor = hello.last`, `epoch0 = hello.epoch` (None on an old hub). On timeout, failure or an unauthorized close (4001), set `mode = PollOnly` and print one stderr warning ("gh-live: hub unavailable, polling"). Never abort for this.
3. **Snapshot second** (strictly after the hello, so no event can fall between "fetched" and "subscribed"): `prev = fetch()`. Print it in the normal format (`FollowText` / `FollowJson` described in section 4). If this first fetch fails, fall back to exec gh (nothing printed yet).
4. **Main loop.** `select!` over: stream messages, a safety-poll timer, and a settle timer.
   - `Event(seq, ev)`:
     - If `seq <= cursor`, ignore (dedupe by seq). Otherwise `cursor = seq`.
     - If the repo is not ours (case-insensitive) or the command's wake predicate does not match, ignore.
     - Otherwise set `dirty = true`, record `ev_at`, and start or restart the 150 ms debounce.
   - Debounce fires: `snap2 = fetch()`, `changes = diff(prev, snap2)`, emit changes, `prev = snap2`. Then apply the settling rule (2.6).
   - `Tick` (safety poll): `dirty = true`.
   - `Closed` or an error: reconnect with `since = cursor`, backoff 1, 2, 4 ... 60 s, reset on hello. While disconnected the poll timer keeps running (degrades to PollOnly without aborting).
   - On every `Hello` after a reconnect:
     - Gap: `hello.first > cursor + 1` and `cursor > 0`: events were dropped. Mark dirty (one refetch), then `cursor = max(cursor, hello.last)` once `more == false`.
     - Reset: `hello.last < cursor`, or `hello.epoch != epoch0` (when both are present): the hub log was reset, possibly regrown past our cursor. Mark dirty, set `cursor = hello.last` after the replay, and `epoch0 = hello.epoch`. Replayed events from a reset are only treated as dirty marks (never as authoritative).
     - `more == true`: reconnect with `since =` the last received seq, and repeat. Advance the cursor to `hello.last` only when `more == false`.
5. **Why there is no gap and no duplicate:**
   - Every change after the hello (t0) either produces an event (delivered, since we subscribed before the snapshot) or does not (caught by the safety poll).
   - A change between hello (t0) and the snapshot (t1) appears in the snapshot and again as an event. The extra refetch yields an empty diff and prints nothing.
   - Gap or reset handling costs one extra refetch, never a wrong print.
   - Dedupe by seq is only an optimization. Correctness comes from snapshot diffing.
6. **Settling retry (graft: GitHub read-after-write lag).** Applies only to event-triggered refetches:
   - If the diff is empty, schedule up to 2 more refetches, at +2 s and +4 s after the first. A new event cancels and restarts the sequence. If the event carries a time (`at` or touch `updated_at`) and any snapshot item's `updatedAt` is older than it, treat the snapshot as "behind" and retry the same way. Otherwise stop after the two retries.
   - Stated floor: webhook lag is typically 1-3 s. Evented changes show in about 1-3 s. Non-evented changes show within the poll interval.
7. **Safety poll and pending poll** (graft from hub-cache, client-side):
   - Default intervals: `pr list --follow` and `issue list --follow` 60 s; `run list --follow` 10 s; `run watch` uses `-i` (default 3 s, minimum 1); `pr checks --watch` uses `-i` (default 10 s).
   - If the latest snapshot has a non-terminal item (a run queued or in progress, a check pending, `mergeable == UNKNOWN`), the poll interval is `min(configured, 10 s)` until all are terminal. This covers in-progress transitions that have no webhook until `workflow_job`/`check_run` are subscribed in 0.6.
   - REST polls send `If-None-Match`. A 304 means "unchanged" (free in quota). GraphQL costs 1 point per call from its own 5000/h bucket.
8. **Failure after first output.** After the first byte is printed we cannot fall back. A failing fetch:
   - 403/429 or `retry-after`: sleep for that duration, warn once to stderr, keep going.
   - Other errors: retry with backoff.
   - 5 consecutive failures: print the error to stderr and exit 1.
9. **Termination:**
   - `run watch`: when the run is completed. Print gh's final line (`Run <name> (<id>) has already completed with '<conclusion>'` if already complete at start). `--exit-status`: exit 1 if conclusion is not success, else 0.
   - `pr checks --watch`: when nothing is pending. Exit 1 if any failed, else 0. `--fail-fast`: exit 1 at the first failure.
   - `--follow`: Ctrl-C (exit 2), `--timeout S` (exit 124, gh-live only), or `--count N` rows.
10. **Testability.** `join::run(transport: &dyn Transport, wake: mpsc::Receiver<WakeMsg>, clock: &dyn Clock, out: &mut dyn Write, cfg)` takes the wake source as a channel, so tests script it without a network. There are no async traits.

### 2.4 Edge cases from the judges' worst flaws

| Flaw | Mitigation |
|---|---|
| Replica lag gives an empty diff and nothing prints until the poll | Settling retry (2.3 step 6) plus the pending poll |
| In-progress runs and `check_run` have no webhook | Pending poll at 10 s until 0.6 subscriptions |
| `pr checks` byte order differs from gh | `PrChecksText` and `PrChecksWatch` gated. Exact comparator ported from cli/cli at the gh 2.102.0 tag. Parity uses unsorted exact bytes. |
| `-q` subset differs from gojq | `-q` passthrough in 0.5.0 |
| Hub reset and regrowth beyond the cursor | `hello.epoch` (section 5) |
| Hub down | PollOnly with one warning, never abort. Retry connect in the background every 60 s. |
| Slow user token / low quota | Read `x-ratelimit-remaining` from response headers (never `/rate_limit`, which lags). At 0, or on `retry-after`, passthrough (one-shot) or back off (watch). |
| Stale `GH_TOKEN` used for another account | Not applicable in 0.5.0 (no cache). The 0.6 cache keys by ghuser. |

---

## 3. Files and modules (parallel ownership)

Paths relative to `/Users/taku/ws/snomiao/gh-live/tree/main`. Lane = one implementer. A file has exactly one owner. Other lanes depend on it only through the public items listed. Before editing `cli/src/main.rs`, re-grep it (it is 594 lines now and an in-flight rustify merge touched it: `mod js_fallback`, npm launcher path). The dispatcher hook must run before the js_fallback logic and must not alter it.

### Order of PRs (to avoid conflicts)

- PR 0: lane A moves `Hub`, `stream_url`, `session`, `follow`, `Frame` and `env`/`config_path` from `main.rs` into `hubstream.rs` (move only, no behavior change).
- PR 0b: lane B commits `compat/types.rs`, `compat/registry.rs` skeleton and `compat/gate.rs`.
- Everything else branches from PR 0 and PR 0b.

### Shared types first (lane B, `cli/src/compat/types.rs`)

```rust
pub struct Repo { pub owner: String, pub name: String }        // original case; compare lowercase
pub enum Reason { Flag(String), Tty, Web, Template, Jq, Host, Repo, Owner, Gate(Feature),
                  NoToken, Empty, Http(u16), Parse, Hub, Disabled }
pub struct Fallback(pub Reason);                               // "exec real gh with original argv"
pub type Res<T> = Result<T, Fallback>;

pub struct RestResp { pub status: u16, pub etag: Option<String>, pub body: serde_json::Value,
                      pub link_next: Option<String>, pub rl_remaining: Option<u32>, pub retry_after: Option<u64> }
pub trait Transport: Send + Sync {
    fn graphql(&self, query: &str, vars: &serde_json::Value) -> Res<serde_json::Value>;
    fn rest(&self, path: &str, etag: Option<&str>) -> Res<RestResp>;   // 304 => status 304, body Null
    fn rest_paged(&self, path: &str, max_items: usize) -> Res<Vec<serde_json::Value>>;
}
pub trait Clock { fn now_ms(&self) -> i64; }                   // GH_LIVE_NOW overrides in tests

pub struct Out { pub stdout: String, pub stderr: String, pub code: i32 }

pub struct WakeSpec { pub kinds: &'static [&'static str], pub predicate: fn(&serde_json::Value, &Parsed) -> bool,
                      pub safety_poll_secs: u64 }
pub trait Command: Sync {
    fn feature(&self, p: &Parsed) -> Feature;                  // for the graduation gate
    fn parse(&self, argv: &[String]) -> Res<Parsed>;           // strict flag table; unknown => Fallback(Flag)
    fn fetch(&self, t: &dyn Transport, c: &dyn Clock, p: &Parsed, repo: &Repo) -> Res<Snapshot>;
    fn render(&self, s: &Snapshot, p: &Parsed, c: &dyn Clock) -> Res<Out>;   // exit code in Out.code
    fn wake(&self, p: &Parsed, repo: &Repo) -> Option<WakeSpec>;             // None => not watchable
    fn diff(&self, prev: &Snapshot, next: &Snapshot, p: &Parsed) -> Vec<Change>;
    fn is_pending(&self, s: &Snapshot) -> bool;                // drives the pending poll
}
pub enum Change { Upsert(Key, Row), Remove(Key) }
pub trait Store { fn get(&self, key: &str) -> Option<Vec<u8>>; fn put(&self, key: &str, v: &[u8]); }  // 0.6 seam
pub struct NoStore;
```

### Per-file list

| File | Lane | Contents and public functions |
|---|---|---|
| `cli/src/main.rs` | A (small edits only) | Add `mod compat; mod hubstream; mod live; mod render; mod gh;`. First line of `main()`: `if let Some(code) = compat::try_dispatch(args_os()) { std::process::exit(code) }`. Add `#[command(external_subcommand)] External(Vec<OsString>)` to `Cmd` that calls `compat::realgh::exec_passthrough`. Add the `shim` subcommand. Nothing else changes. |
| `cli/src/hubstream.rs` | A | Moved code plus `Hub.base` (`https://host`, `http://` for localhost, derived from the same input as `stream_url`), `Hello.epoch: Option<String>` parsed, `pub fn config_owners() -> Vec<String>` (reads `apps[].owner` from config.json, lowercased), `pub fn first_frame(since, touch: bool, key) -> String`. `Hub` must not derive `Debug` with the key. All errors and traces redact it. |
| `cli/src/compat/mod.rs` | B | `try_dispatch`, mode detection, classification pipeline, `fast_owner`, serve/exec decision, trace. |
| `cli/src/compat/types.rs` | B | The shared types above. |
| `cli/src/compat/registry.rs` | B | The single place where commands are registered: `pub fn lookup(group: &str, sub: &str) -> Option<&'static dyn Command>`. One line per command: `("pr","list") => &cmd::pr::LIST`, and so on. Other lanes add their own line (one-line merge). |
| `cli/src/compat/gate.rs` | B | `enum Feature`, `GRADUATED`, `pub fn allowed(f: Feature) -> bool` (also honors `GH_LIVE_EXPERIMENTAL=1`). |
| `cli/src/compat/args.rs` | B | `pub struct FlagSpec { long, short, takes_value, repeatable }`, `pub fn parse(spec: &[FlagSpec], argv) -> Res<Raw>`. Handles `-L30`, `-L 30`, `--limit=30`, bundled shorts, `--` and positional args. Unknown flag means `Fallback(Flag)`. |
| `cli/src/compat/realgh.rs` | B | `find_real_gh()`, `exec_passthrough(argv) -> !`, recursion guard. |
| `cli/src/compat/repo.rs` | B | `resolve(raw, env, cwd) -> Res<Repo>`. Reads `.git/config` directly (no git spawn). Handles worktree `.git` files and commondir, ssh and https remotes, case-insensitive. `gh-resolved=base` on a remote wins. Otherwise exactly one distinct github.com repo among remotes is required. `current_branch()` reads HEAD (used by 0.5.1 `NoArgPr`). |
| `cli/src/compat/shim.rs` | B | `gh-live shim install [dir]` creates a `gh` symlink (default `~/.gh-live/bin`, prints the PATH line, never edits shell rc files), `shim uninstall`, `shim status`. |
| `cli/src/gh/http.rs` | C | `UreqTransport { agent, token_fn }: Transport`. Lazy token. Headers: `User-Agent: gh-live/<ver>`, `Accept-Encoding: gzip`, `X-GitHub-Api-Version: 2022-11-28`, REST `Accept: application/vnd.github+json`. Timeouts: connect 3 s, total 20 s. Link-header pagination. Never logs the token. `install_default()` once. Maps every non-2xx to `Fallback(Http(code))` (except 304 on REST, returned to the caller). |
| `cli/src/gh/queries.rs` | D | GraphQL strings. Copy exact selections from `GH_DEBUG=api gh ...` output at gh 2.102.0 (cli/cli is MIT; keep the attribution comment). `pr_list(fields)`, `pr_view(fields)`, `issue_list(fields)`, `issue_view(fields)`, `pr_checks`. Field name to fragment map. |
| `cli/src/cmd/pr.rs` | D | `pub static LIST`, `VIEW`. |
| `cli/src/cmd/issue.rs` | D | `pub static LIST`, `VIEW`. |
| `cli/src/cmd/run.rs` | E | `pub static LIST`, `VIEW`, `WATCH`. REST `actions/runs`, `runs/{id}`, `runs/{id}/jobs?per_page=100`, annotations. |
| `cli/src/cmd/checks.rs` | E | `pub static CHECKS`. Bucket mapping, exit codes, and the row comparator ported from `pkg/cmd/pr/checks` at the 2.102.0 tag. |
| `cli/src/render/json.rs` | F | `project(value, fields) -> Value`, `to_gh_string(value) -> String` (sorted keys, compact, trailing newline), field validation against allowed sets. |
| `cli/src/render/time.rs` | F | RFC3339 parse and format (about 60 lines, no chrono, civil-from-days), `elapsed(secs) -> "1s"/"18m23s"/"1h2m3s"`, `fuzzy_ago` ported from gh `text.FuzzyAgo`, `SystemClock`, `FixedClock` (`GH_LIVE_NOW`). |
| `cli/src/render/table.rs` | F | Tab-row helpers, label join `", "`, state strings (`OPEN/MERGED/CLOSED/DRAFT`). |
| `cli/src/render/jq.rs` | F | 0.5.0 stub: `pub fn run(expr, json) -> Res<String>` returns `Fallback(Jq)`. 0.5.1 fills the strict subset. |
| `cli/src/live/join.rs` | G | `pub fn run(...)` from 2.3. Owns the debounce, settle, poll, reconnect and termination logic. Builds its own current-thread tokio runtime. |
| `cli/src/live/diff.rs` | G | Generic keyed diff helpers: `diff_rows(prev, next) -> Vec<Change>`. |
| `cli/src/cache.rs` | G | Only `Store` and `NoStore` (the 0.6 seam). |
| `cli/Cargo.toml` | H | Add ureq (section 6). Dev-deps. Version stays until the owner says publish. |
| `cli/tests/**`, `cli/tests/fixtures/**` | I | Fixtures, fake gh, fake hub, golden files (section 7). |
| `scripts/capture-golden.sh`, `scripts/parity.ts` | I | Section 7. |
| `.github/workflows/ci.yml` | H | Size gate, aws-lc gate, provider smoke test. Do not touch `release.yml` or the rustify files. |
| `worker/src/events.ts`, `worker/src/events.test.ts` | J | `touch` summarize, `epoch`-independent. Section 5. |
| `worker/src/index.ts` | J | `epoch` in hello, `touch` first-frame flag and delivery rule, meta table. |
| `worker/src/mcp.ts` | J | Make sure `touch` is never returned by `wait_events` or `list_events`. |
| `docs/protocol.md`, `README.md`, `docs/agents.md` | J | Hello `epoch`, `touch`, fix the stale health JSON (`features`), document the compat commands and kill switches. |

Registration summary: commands are registered only in `cli/src/compat/registry.rs`. The gate is only in `compat/gate.rs`.

---

## 4. Per-command spec (gh 2.102.0 behavior, non-TTY)

Global rules for all commands:
- `-R/--repo OWNER/REPO` is the only global flag. Output is tab-separated with no header and no ANSI. JSON keys are sorted alphabetically and compact (one line plus newline). Exit codes: 0 ok; 1 failure; 2 cancelled; 4 auth (only ever from real gh); 8 pending (`pr checks`).
- `--json f1,f2`: every field must be in the command's whitelist. Otherwise passthrough, so gh prints its own unknown-field error and list.
- Passthrough, always: `-q/--jq` and `-t/--template` (0.5.0), `-w/--web`, TTY, `-S/--search`, `--app`, `--mention`, `--type`, unknown flags, non-github.com host, non-covered owners.
- `-L` default 30 (pr/issue), 20 (run). Values over 100 use pagination (GraphQL cursor, REST `Link: rel=next` followed literally).

### 4.1 `pr list`
- Flags served: `-R`, `-s/--state open` (default; `closed`, `merged` and `all` pass through in 0.5.0), `-L`, `-B/--base`, `-H/--head` (plain branch name only; `owner:branch` passes through), `--json`.
- Passthrough in 0.5.0: `-A`, `-a`, `-l`, `-d`, `-S`, `--app`, `-w`.
- Fetch: one GraphQL `pullRequests(states:[OPEN], first:min(L,100), orderBy:{CREATED_AT,DESC}, baseRefName, headRefName)`, paged when `L > 100`.
- Text columns: `number<TAB>title<TAB>headRefName<TAB>STATE<TAB>updatedAt`. STATE is `OPEN|MERGED|CLOSED|DRAFT` (an open draft prints `DRAFT`). A fork PR prints `owner:branch` in the head column. updatedAt is RFC3339 with `Z`.
- `--json` whitelist: `number title state isDraft closed headRefName baseRefName headRefOid author labels assignees createdAt updatedAt closedAt mergedAt url id body milestone isCrossRepository headRepositoryOwner`. Shapes follow gh: author `{id,is_bot,login,name}`, labels `{id,name,description,color}`, uppercase states.
- `--follow` (feature `FollowText`/`FollowJson`): see 4.9.

### 4.2 `issue list`
- Flags served: `-R`, `-s open` (default), `-L`, `--json`. Passthrough: `-l`, `-A`, `-a`, `-m`, `-S`, `-s closed|all`, `--mention`, `--type`, `-w`.
- Fetch: one GraphQL `issues(states:[OPEN], first, orderBy CREATED_AT DESC)`. It must not return PRs, so use GraphQL rather than REST `/issues`.
- Text: `number<TAB>STATE<TAB>title<TAB>labels<TAB>updatedAt`. Labels are names joined with `", "`. No labels leaves two adjacent tabs.
- `--json` whitelist: `number title state stateReason closed labels assignees author milestone createdAt updatedAt closedAt body url id`.

### 4.3 `pr view <number|url>`
- No argument, or a branch argument, passes through in 0.5.0 (gate `NoArgPr`, 0.5.1). `-c/--comments` and `-w` pass through.
- Fetch: one GraphQL.
- Text (pipe), a block of `key:<TAB>value` lines, then a `--` line, then the body markdown: `title`, `state`, `author` (`login (Name)`), `labels`, `assignees`, `reviewers`, `projects`, `milestone`, `number`, `url`, `additions`, `deletions`, `auto-merge`. Exact text comes from goldens (gated `PrViewText`).
- `--json` whitelist: the list fields plus `reviewDecision mergeable mergeStateStatus additions deletions changedFiles statusCheckRollup latestReviews reviewRequests mergedBy baseRefOid headRepository`. Passthrough for `comments reviews commits files closingIssuesReferences projectCards projectItems reactionGroups autoMergeRequest fullDatabaseId potentialMergeCommit mergeCommit`.

### 4.4 `issue view <number|url>`
- Same rules. `-c` and `-w` pass through. Text keys: `title state author labels comments assignees projects milestone issue-type parent sub-issues sub-issues-completed blocked-by blocking`, `--`, body (golden-defined, gated `IssueViewText`).
- `--json` whitelist: the issue list fields. Sub-issue and relation fields pass through.

### 4.5 `pr checks <number|url>`
- Flags: `-R`, `--json`, `-i`, `--watch`, `--fail-fast`. `--required` and `-w` pass through. No argument or branch passes through (0.5.0). `--json` with `--watch` passes through.
- Fetch: one GraphQL on the PR's head commit `statusCheckRollup.contexts` (`CheckRun`: name, status, conclusion, startedAt, completedAt, detailsUrl, workflow via `checkSuite.workflowRun`; `StatusContext`: context, state, targetUrl, description, createdAt). Copy the selection from the `GH_DEBUG=api` trace.
- Text row: `name<TAB>bucket<TAB>elapsed<TAB>link<TAB>description`. The trailing tab and empty description exist for CheckRuns. A StatusContext puts its description in column 5. Elapsed is `0` for pending and skipped. Bucket mapping, ported from the gh source (verify against it, do not trust this summary): SUCCESS to `pass`; SKIPPED and NEUTRAL to `skipping`; FAILURE, ERROR, TIMED_OUT, STARTUP_FAILURE and ACTION_REQUIRED to `fail`; CANCELLED to `cancel`; everything else (PENDING, IN_PROGRESS, QUEUED, WAITING, EXPECTED) to `pending`. Row order: use gh's comparator (port it). Gate `PrChecksText`.
- `--json` fields: `bucket completedAt description event link name startedAt state workflow`. completedAt is `0001-01-01T00:00:00Z` while running. API (rollup) order. `--json` exits 0 even if checks fail.
- Exit codes (text mode): 8 if any pending; 1 if any failed; else 0. Port the precedence from gh (failure before pending). No checks: passthrough (empty rule).
- `--watch` (gate `PrChecksWatch`; implemented with `live/join`):
  - Print `Refreshing checks status every N seconds. Press Ctrl+C to quit.`, a blank line, then the table.
  - Reprint the block when it changes (documented deviation), plus the first block and the final block.
  - Wake on hub kinds `check` (prs contains N or sha equals head sha), `pr` synchronize for N, and `touch` for N. Also the 10 s pending poll.
  - Ends when nothing is pending. Exit 1 on any failure, else 0. `--fail-fast` ends at the first failure.

### 4.6 `run list`
- Flags served: `-R`, `-b/--branch`, `-e/--event`, `-s/--status`, `-L`, `-u/--user`, `-c/--commit`, `--json`. Passthrough: `-w/--workflow`, `-a/--all`, `--created`.
- Fetch: one REST `GET /repos/{o}/{r}/actions/runs?per_page=min(L,100)&branch=&event=&status=&actor=&head_sha=&exclude_pull_requests=true`. `workflowName` = run `name` (no `/workflows` call). Parity must prove this holds for renamed workflows.
- Text: `status<TAB>conclusion<TAB>displayTitle<TAB>workflowName<TAB>headBranch<TAB>event<TAB>databaseId<TAB>elapsed<TAB>createdAt`. Running runs have status `in_progress` or `queued` and an empty conclusion. Elapsed: completed runs use `updated_at - run_started_at`; otherwise `now - run_started_at` (fallback created_at); negative gives `0s`; format `1s`, `18m23s`, `1h2m3s`.
- `--json` fields: `attempt conclusion createdAt databaseId displayTitle event headBranch headSha name number startedAt status updatedAt url workflowDatabaseId workflowName`.
- Follow: `FollowText`, safety poll 10 s, wake on hub kind `check` with source workflow_run, plus `touch` runs.

### 4.7 `run view <run-id>`
- Run id is required (no id passes through). Flags: `-R`, `--json`, `--exit-status`, `-v/--verbose`, `-a/--attempt` (passthrough in 0.5.0). `-j/--job`, `--log`, `--log-failed` and `-w` pass through.
- Fetch: wave 1 is `GET actions/runs/{id}` and `GET actions/runs/{id}/jobs?per_page=100` in parallel. Wave 2 (text mode only) is `check-runs/{job_id}/annotations` for failed jobs only.
- `--json` fields: the run list set plus `jobs` (each: `completedAt conclusion databaseId name startedAt status steps url`, plus the check-run link as gh prints it).
- Text, in gh's glyphs even in a pipe (`✓` success, `X` failure, `*` in progress, `-` skipped): a blank line, `✓ <branch> <workflow> · <runId>`, `Triggered via <event> <FuzzyAgo>`, blank, `JOBS`, job lines `✓ <name> in <duration> (ID <id>)` (`-v` adds steps indented), blank, `ANNOTATIONS` and `! <msg>` plus `<job>: <path>#<line>` lines, then the footer `For more information about the job, try: gh run view --job=ID` and `View this run on GitHub: <url>`. Exact text from goldens (gate `RunViewText`).
- `--exit-status`: exit 1 if the run failed (conclusion not success), else 0. Without the flag the exit is always 0.

### 4.8 `run watch <run-id>`
- Flags: `-R`, `-i/--interval` (default 3), `--compact`, `--exit-status`. No id passes through. `--compact` passes through until its step output is golden-matched.
- Each cycle: run + jobs fetched in parallel; wake on hub kind `check` source workflow_run whose url contains `/actions/runs/<id>` (and `touch` with the same run id). The 10 s pending poll applies only when the interval is larger.
- Output copies gh in a pipe: `Refreshing run status every N seconds. Press Ctrl+C to quit.`, a blank line, the run view body (with steps), a blank line. It reprints only when the rendered body changes (documented deviation). An already-completed run prints `Run <name> (<id>) has already completed with '<conclusion>'` and exits.
- `--exit-status`: 1 on a failed run, otherwise 0. Ctrl-C: exit 2. Gate `RunWatch`.

### 4.9 `--follow` (gh-live only, `pr list`, `issue list`, `run list`)
- First the full snapshot in the normal format. Then, per change, one line:
  - text: a marker plus TAB plus the normal row: `+` new row, `~` changed row, `-` row left the filter (for `-` the key only: the number or id).
  - `--json`: JSON Lines `{"op":"snapshot|upsert|remove","item":{...}}`. The snapshot is emitted as one `snapshot` line per item.
- Flags `--timeout S` (exit 124) and `--count N` exist only in follow mode. A closed or merged PR that leaves the open set prints once as `-`.
- Passes through to gh? No: gh would reject `--follow`, so it is only valid in gh-live.

### 4.10 Passthrough exactness
Passthrough execs real gh with the original argv bytes, in the same cwd and env, plus `GH_LIVE_ACTIVE=1`. Stdout, stderr and exit code are gh's own.

---

## 5. Hub / worker changes (additive, backward compatible)

Needs the owner's go-ahead to deploy (production hub). Use the `deploy-hub` skill. The CLI must not depend on these (feature-detect), so 0.5.0 works on the deployed hub as is.

**H1. `epoch` in `hello`.**
- A random id created once per Durable Object lifetime and stored in the DO's SQLite table `meta(k TEXT PRIMARY KEY, v TEXT)` under key `epoch`. Create it in the constructor with `CREATE TABLE IF NOT EXISTS` and `INSERT OR IGNORE`.
- Hello becomes `{"hello":{"first":F,"last":L,"more":bool,"epoch":"<id>"}}` (keep the existing field names exactly; verify them in `index.ts` before editing). Old clients ignore the field.
- Purpose: detect "reset then regrow past the old cursor", which `last < since` cannot see.

**H2. `touch` kind (opt-in).**
- `summarize()` additionally emits `{kind:"touch", item:"pr"|"issue"|"run"|"comment"|"review", action, repo, private, sender, number?, id?, attempt?, status?, <time field>}` for events already subscribed and already arriving but dropped today. Actions to cover:
  - `pull_request`: edited, assigned, unassigned, review_requested, review_request_removed, milestoned, demilestoned, auto_merge_enabled, auto_merge_disabled, locked, unlocked
  - `issues`: edited, assigned, unassigned, milestoned, demilestoned, typed, untyped, pinned, unpinned, transferred, deleted, locked, unlocked
  - `issue_comment`, `pull_request_review_comment`: edited, deleted
  - `pull_request_review`: edited, dismissed
  - `workflow_run`: requested, in_progress
  - Use the same time field name the existing events use (verify in `events.ts`; touch uses the item's `updated_at` where present).
- Delivery rule: a client receives `touch` events only if its first frame has `"touch":true` or its `kinds` includes `touch`. Default `watch`, `tail`, MCP `wait_events` and `list_events` never include `touch`. Existing events (opened, synchronize, closed, labeled, comment created, review submitted, check completed) are unchanged and also wake clients.
- Touch events share the existing 1000-event ring (KEEP stays 1000). Keep a counter of reseeds caused by gaps (CLI trace only) so the owner can decide on raising KEEP later.
- The first frame fields `repos` and `touch` do not exist today (`webSocketMessage` reads `auth`, `since`, `all`). Add only `touch`. Repo filtering stays client-side.

**H3. Docs.** Update `docs/protocol.md`: hello `epoch`, `touch`, and the stale health JSON (it omits `features:["apps"]`).

No REST proxy, no token minting, no new endpoint in 0.5.0.

**Phase 2 (owner action, 0.6, not part of 0.5.0).** Subscribe both apps (snomiao id 6156552, snolab id 6165660) to `check_run` and `workflow_job` in each app's settings page (permissions `checks` and `actions` are already granted, so no new-permission prompt). Then add the two events to `GITHUB_EVENTS`, to `default_events` in `app.ts`, and to the repo-hook list in `setup/lib.ts`. Add quiet kinds (`job`, `checkrun`) excluded from default kind sets.

---

## 6. Dependencies (with versions)

`cli/Cargo.toml`:
```toml
ureq = { version = "3.6", default-features = false, features = ["rustls-no-provider", "rustls-webpki-roots", "gzip"] }

[dev-dependencies]
tokio = { version = "1", features = ["test-util"] }   # paused time, dev only
```
- Do not enable ureq's default features (they pull aws-lc-rs). No new TLS provider: the existing `rustls` ring-only dependency stays the only one.
- Call `rustls::crypto::ring::default_provider().install_default().ok()` once, before the first ureq request (verified necessary).
- No chrono, regex, serde derive, reqwest, hyper, or jaq in 0.5.0. Tokio features stay `rt, macros, time, net, signal`.
- New transitive crates are small: ureq, ureq-proto, base64, percent-encoding, utf8-zero, flate2, miniz_oxide.
- CI gates:
  - `cargo tree -i aws-lc-rs` and `cargo tree -i aws-lc-sys` must print nothing.
  - The stripped release binary must be at most 2.2 MB (measured: ureq alone took 1.70 MB to 1.95 MB; expect about 2.1 MB with the new modules). Run `cargo-bloat` in PR 1 to confirm.
  - Provider smoke test: a test makes the first HTTPS request (to the hub root or a local TLS-less fake is not enough; use a real `https://` GET, skipped offline) and must not panic with "No CryptoProvider".

---

## 7. Test plan

### 7.1 Unit tests (cargo test, no network)
1. Argv parser table (`args.rs`, each command). Every row asserts serve vs passthrough:
   - `-L30`, `-L 30`, `--limit=30`, `-sopen`, `-R a/b` before or after the subcommand, and combined short flags.
   - Passthrough: `-q`, `-t`, `-w`, `--web`, `-S`, `-A`, `-l` (PR), `-s merged`, an unknown flag, an unknown JSON field, TTY, `GH_FORCE_TTY`, `GH_HOST=ghe.example`, a foreign owner, missing config, no id (`run view`), `--log`, `--comments`, `pr checks --required`, `pr checks` with no argument.
2. `repo.rs` against fixture `.git/config` files: origin only, origin plus upstream (ambiguous means passthrough), `gh-resolved=base`, a worktree `.git` file, ssh and https remotes, a non-github host, mixed case.
3. Formatters against goldens captured from real gh 2.102.0: tab rows (including DRAFT, fork `owner:branch`, empty labels), JSON key order and shapes, elapsed (`1s`, `18m23s`, `1h2m3s`, `0s`), RFC3339 and civil date (leap years), `fuzzy_ago`, with `GH_LIVE_NOW` fixed.
4. `checks.rs`: bucket and exit-code table for every state; comparator on a captured set; fail-before-pending precedence.
5. `realgh.rs`: skips itself by canonical path, honors `GH_PATH`, refuses a self-target, and does not loop under `GH_LIVE_ACTIVE`.
6. Redaction: with `GH_LIVE_TRACE=1` and a fake key, assert the key and the GitHub token appear nowhere in stdout, stderr or panic output.
7. Provider smoke test (6 above) and the `Hub` Debug-redaction test.

### 7.2 Passthrough tests (fake real gh)
A script at `cli/tests/fixtures/fake-gh.sh`, selected via `GH_LIVE_REAL_GH`, echoes its argv and exits with a code taken from an env var. For each of: unknown flag, TTY, other host, other owner, missing token, HTTP 404, 403, 429, 500, malformed JSON, empty result in text mode: assert the fake receives the identical argv and that gh-live's exit code equals the fake's. Assert nothing was printed before the exec.

### 7.3 Transport fakes and command tests
`FakeTransport` (hand-written) replays recorded GraphQL and REST bodies from `cli/tests/fixtures/<cmd>/<case>.json` (recorded from public repos, tokens scrubbed). Expected outputs come from real gh on the same data. Cases per command: each default text format, each `--json` field, pagination (`-L 150`), a draft PR, a fork PR, a PR with no labels, a failed run with annotations, a cancelled run, a skipped job.

### 7.4 Join algorithm tests (deterministic, tokio paused time, fake wake channel)
Each case asserts the exact emitted lines:
1. Hello(10), snapshot A, Event(11), snapshot B: the diff is printed.
2. Event arrives before the snapshot finishes (duplicate): nothing extra is printed.
3. Same seq delivered twice: one refetch.
4. Gap on reconnect (`first > cursor+1`): one refetch.
5. Reset (`last < cursor`): one refetch, and the cursor moves to `hello.last`.
6. Epoch change with `last > cursor`: one refetch (the case that `last < cursor` cannot see).
7. `more=true` across 3 pages: the cursor advances only at `more=false`.
8. Replica lag: the event triggers a fetch that equals `prev`; the retry at +2 s shows the change. A second event during the settle window restarts it.
9. 304 or an identical snapshot with no event: no output.
10. Hub unreachable at start: one stderr warning and polling continues. The stream recovers and the loop returns to normal.
11. Non-evented change: caught by the poll (paused time).
12. Pending poll: an in-progress run polls at 10 s; stops once terminal.
13. After the first byte, a fetch 429 with `retry-after`: sleeps, warns once, continues. 5 consecutive failures exit 1.
14. `--fail-fast`, `--exit-status`, termination and exit codes (0, 1, 8, 124, 2).
15. Property test with a seeded LCG over mutate/emit/delay/drop/duplicate/reorder interleavings against a `FakeWorld`: after quiescence plus the safety poll, the printed state equals the world; the cursor never decreases; no dropped event is ever silently trusted.

### 7.5 Worker tests (bun)
- `touch` summarize per action (table), default kinds exclude `touch`, opt-in via first frame and via `kinds`, MCP never returns `touch`.
- `hello.epoch` is present and stable across reconnects, and differs after a simulated reset.
- Existing tests still pass (`events.test.ts`, `app.test.ts`).

### 7.6 Parity harness (nightly CI with a read-only token, and local with `GH_LIVE_VERIFY=1`)
- `scripts/capture-golden.sh` runs real gh 2.102.0 over public repos and saves stdout, stderr and exit code.
- `scripts/parity.ts` runs about 60 cases per feature on snomiao/otoji, snomiao/agent-yes and one snolab repo through real gh and gh-live (with `GH_LIVE_EXPERIMENTAL=1`), diffing stdout and exit code byte for byte. Only relative-time fields are normalized, via `GH_LIVE_NOW`. `pr checks` rows are compared in order (never sorted).
- `GH_LIVE_VERIFY=1` (dev only): runs real gh and the fast path, diffs, warns on a difference, and returns gh's output. It appends mismatches to `~/.cache/gh-live/verify.log`.
- Pin gh 2.102.0 in CI. A parity failure removes the feature from `GRADUATED` (never a guess).

---

## 8. Acceptance checks by hand (real repos; read-only)

Run with `bash -c` or zsh (process substitution). Use `GH_LIVE_EXPERIMENTAL=1` for gated features. Pick quiet repos so `updatedAt` does not change between the two runs.

1. Identity of output, one-shot:
```
for cmd in "pr list -R snomiao/otoji" "pr list -R snomiao/agent-yes -L 50" "issue list -R snomiao/agent-yes" "run list -R snomiao/otoji" "run list -R snomiao/otoji -b main -L 5"; do
  diff <(gh $cmd; echo "rc=$?") <(GH_LIVE_EXPERIMENTAL=1 gh-live $cmd; echo "rc=$?") && echo "OK $cmd"
done
```
   Expect identical bytes. Repeat with `--json number,title,state,labels,author` and `--json` of every whitelisted field.
2. `pr view N` and `issue view N` (text and `--json`), `pr checks N` (text and `--json`, a PR with at least 7 checks: for example snomiao/otoji#166, and the 15-check PR on a repo that has one), and `run view <id>` (text, `-v`, `--json`, `--exit-status` on a failed run). Compare `echo $?` as well.
3. Passthrough: `gh-live pr list -R oven-sh/bun` (foreign owner) must run real gh unchanged (`GH_LIVE_TRACE=1` shows `Owner`). `gh-live repo view -R snomiao/otoji` and `gh-live auth status` pass through. In a terminal (TTY), `gh-live pr list` passes through. With `-q` and `-w` it passes through.
4. Shim and extension:
   - `gh-live shim install`, put the printed directory first in PATH, then `which gh` shows the shim. `gh pr list -R snomiao/otoji` is served. `gh auth git-credential` and `gh repo view` pass through. `git push` with the gh credential helper still works.
   - `gh extension install snomiao/gh-live` (or `cd <dir with executable gh-live> && gh extension install .`), then `gh live pr list -R snomiao/otoji` works. `GH_PATH` is honored. `gh live status` is the hub status.
5. Timing (5 runs, median): `pr list`, `pr view --json`, `pr checks`, `run list`, `run view` against gh. Expected: `pr checks` about 2x faster, `run view` about 2.5x, `run list` about 2x, `pr view` text about 2x, `pr list` and `issue list` about 10-15% faster. Process start under 5 ms for passthrough (`GH_LIVE_TRACE=1`, `time`).
6. Follow and watch (needs an owner action to trigger a change, such as re-running a workflow or opening and closing a test issue in a snomiao repo):
   - `gh-live run list -R snomiao/otoji --follow`: the new run appears within about 3 s as a `+` row. Status changes appear as `~` rows (within 10 s until 0.6).
   - `gh-live run watch <id> -R snomiao/otoji --exit-status` on an in-progress run: it refreshes, and the exit code matches gh on a failed run.
   - Kill the network briefly: one stderr warning, then recovery. Stop the hub key: one warning, polling continues.
7. Size and deps: `cargo tree -i aws-lc-rs` and `-i aws-lc-sys` print nothing. `ls -l target/release/gh-live` is at most 2.2 MB. First HTTPS call does not panic.
8. Secrets: `GH_LIVE_TRACE=1 gh-live pr list -R snomiao/otoji 2>&1 | grep -c "$(jq -r .key ~/.config/gh-live/config.json)"` prints 0 (never echo the key itself).

---

## 9. Risks and what we cut

### Risks
1. **Output parity is the main risk.** Mitigations: strict whitelists, goldens, the graduation gate, passthrough on any doubt. The riskiest pieces are `pr checks` row order and `run view`/`run watch` text, which are gated and last to graduate.
2. **The 0.5.0 latency win is modest for `pr list`, `issue list` and `pr view --json`** (one GraphQL call each; GitHub's roughly 300 ms authenticated floor dominates). The real wins are `pr checks`, `run view`, `run list`, `pr view` text, and watch commands. Going below the floor needs the 0.6 cache.
3. **Staleness floor for watches.** Webhook lag is typically 1-3 s. Non-evented changes (edits without `touch`, in-progress run steps, per-check transitions until 0.6) wait for the poll. The guarantee is stated plainly: evented changes within about 1-3 s, everything else within the poll interval.
4. **GraphQL has no ETag.** Each poll costs 1 point from a separate 5000/h bucket. The default polls (60 s, 10 s) cost about 60-360 points an hour. The token is shared with other agents, so check headers, not `/rate_limit`.
5. **Shim recursion** if real-gh discovery is wrong: covered by the canonical-path skip, `GH_PATH`, `GH_LIVE_ACTIVE`, and tests.
6. **Dispatcher overhead** on every shimmed `gh` call (including `gh auth git-credential`): the dispatcher must stay a pure argv check with no config read, runtime start or network before the exec for non-matching commands.
7. **A merge conflict risk with the in-flight rustify work** (`js_fallback.rs`, `release.yml`, `scripts/targets.ts`, `npm/gh-live/bin/gh-live.mjs`). Do not touch those. The hook runs before `js_fallback` logic and does not change it. Coordinate PR 0 timing with whoever owns that work.
8. **ureq is synchronous.** One-shot commands use threads for parallel calls. The watch loop bridges the async WS and blocking fetches with `spawn_blocking`.
9. **Block-reprint deviation** in `pr checks --watch` and `run watch` (print on change). A consumer counting blocks would see a difference. Documented.
10. **Apps' own limits:** `@me` and `-A` semantics pass through. Enterprise hosts and multi-remote ambiguity pass through.
11. **Secret hygiene:** the earlier transcript with the webhook secret. Rotation is the owner's call.

### What we cut (and why)
- Hub-side REST cache, installation-token minting, long-poll endpoint (hub-cache design): hub outage gives no speed-up; large production surface; privacy and quota cost.
- Local cache and daemon in 0.5.0: silent staleness risk. Designed in as the `Store` seam. Rules for 0.6, to copy from client-cache: events only mark items dirty; read the watermark before the fetch; items and cursor land in one atomic rename (0600 files, 0700 dirs); key by ghuser and hub host; never cache `mergeable`, `mergeStateStatus`, `reviewDecision`, `statusCheckRollup`, `baseRefOid`; 1-in-20 audit log behind a flag; write-marker so reads right after a write bypass the cache; `GH_LIVE_MAX_STALE` opt-in; pre-warm the GitHub TLS connection during the hub hello.
- Patching state from event payloads: lossy and unordered.
- `-q/--jq` and `-t/--template` in 0.5.0 (0.5.1: strict subset with golden corpus, or jaq behind a cargo feature if at most +250 KB), TTY rendering, `-S`, search-backed filters, merged/closed/all lists, `--comments`, logs, `pr checks --required`, projects, reactions, sub-issues, interactive pickers.
- Statuses permission and `status` webhook: GraphQL rollup returns them anyway.
- `check_run` and `workflow_job` in 0.5.0 (0.6, owner edits both apps).
- reqwest, hyper, a hand-rolled TLS client: size, aws-lc defaults, redirect/chunked/gzip bug surface.
- Public keyless reads.
