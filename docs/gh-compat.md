# gh-compatible fast commands

`gh-live` can answer a handful of read-only `gh` commands itself, with the same output as `gh`, in fewer round
trips. It can also keep a list or a run up to date on your screen (`--follow`, `run watch`), woken by the hub
instead of a timer. Everything else is handed to the real `gh` untouched.

The rule behind all of it: **when in doubt, run `gh`.** gh-live only prints something itself when it is sure the
output is what `gh` would print. Any flag, field, host, repo or error it does not recognize, and any failed
request, ends in `exec gh` with your original arguments, so you see gh's own output and exit code.

> This page describes the 0.5 feature set. Formats are switched on one at a time as they pass a byte-for-byte
> comparison against `gh` (see [what is served by default](#what-is-served-by-default)). Until a format has passed,
> gh-live hands it to `gh`, unless you set `GH_LIVE_EXPERIMENTAL=1`.

## What is served

| Command | Served | Round trips (gh, gh-live) |
|---|---|---|
| `pr list` | text and `--json` | 1, 1 |
| `issue list` | text and `--json` | 1, 1 |
| `pr view <number\|url>` | `--json` and text | 2, 1 |
| `issue view <number\|url>` | `--json` and text | 1-2, 1 |
| `pr checks <number\|url>` | `--json` and text, `--watch` | 4, 1 |
| `run list` | text and `--json` | 2, 1 |
| `run view <run-id>` | `--json` and text | 5, 2 waves |
| `run watch <run-id>` | text | |

All output is for pipes and files: tab-separated, no colors, no header, JSON keys sorted and on one line, exactly
as `gh` prints them when stdout is not a terminal. Independent requests run in parallel over one connection.

### Flags that are served

- everywhere: `-R/--repo OWNER/REPO`, `--json f1,f2` (every field must be one gh-live knows)
- `pr list`: `-s open` (the default), `-L/--limit`, `-B/--base`, `-H/--head` (a plain branch name)
- `issue list`: `-s open` (the default), `-L/--limit`
- `pr view`, `issue view`: a number or URL
- `pr checks`: a number or URL, `-i/--interval`, `--watch`, `--fail-fast`
- `run list`: `-b/--branch`, `-e/--event`, `-s/--status`, `-L/--limit`, `-u/--user`, `-c/--commit`
- `run view`: a run id, `--exit-status`, `-v/--verbose`
- `run watch`: a run id, `-i/--interval`, `--exit-status`

### What is handed to `gh`

- Any other command, flag, `--json` field or global option (only `-R/--repo` is understood as a global flag).
- A terminal: if stdout is a TTY (or `GH_FORCE_TTY` / `CLICOLOR_FORCE` is set), `gh` prints tables, colors and
  relative times, and gh-live leaves that to it.
- `-q/--jq`, `-t/--template`, `-w/--web`.
- Search-backed filters: `pr list -A/-a/-l/-d/-S`, `issue list -l/-A/-a/-m/-S`, `-s closed|merged|all`,
  `--app`, `--mention`, `--type`.
- `pr view` and `pr checks` with no argument or with a branch (they depend on your git upstream setup), `-c/--comments`,
  `pr checks --required`, `pr checks --json --watch`.
- `run view`: no id, `-j/--job`, `--log`, `--log-failed`, `-a/--attempt`. `run list -w/--workflow`, `-a/--all`, `--created`.
  `run watch --compact`.
- `GH_HOST` set to anything but github.com, and a repo on another host.
- A repo gh-live cannot name for sure: no `-R`/`GH_REPO` and a git directory whose remotes point at more than one
  GitHub repo (unless one remote has `gh-resolved = base`).
- No token (`GH_TOKEN`, `GITHUB_TOKEN`, or `gh auth token`).
- Any HTTP failure (401, 403, 404, 429, 5xx), a malformed response, or a response that does not have the expected
  shape. `gh` then prints its own message and exit code.
- An empty list in text mode. `gh` prints its own "no open pull requests" message, and gh-live does not guess it.
  An empty `--json` list is served as `[]`.

Passing through costs under 5 ms: the decision is made from the arguments alone, before any config is read or
network used. Nothing is printed before the handoff, so a fallback never produces half an answer.

## Using it

### Directly

```sh
gh-live pr list -R owner/name
gh-live pr checks 123 --json name,bucket,link
gh-live run list --branch main --json databaseId,status,conclusion
```

Without `-R`, the repo comes from `GH_REPO`, then from the `.git/config` of the current directory (also in a
worktree).

### As a `gh` extension

```sh
gh extension install snomiao/gh-live
gh live pr list -R owner/name
```

In extension mode (`GH_EXTENSION=1`) gh-live's own commands win over a `gh` command of the same name:
`gh live status` is the hub status, not `gh status`. These names are gh-live's: `tail`, `watch`, `wait`, `list`,
`status`, `setup`, `shim`, `help`. For the real `gh` command, call `gh` itself.

### As `gh`: the shim

gh cannot be shadowed by an extension or an alias, so to make plain `gh pr list` fast, put a `gh` that is
gh-live earlier in `PATH`:

```sh
gh-live shim install            # links ~/.gh-live/bin/gh to gh-live, prints the PATH line to add
gh-live shim install ~/bin      # or into a directory you choose
gh-live shim status             # shows whether the shim is installed and where
gh-live shim uninstall
```

`shim install` never edits your shell startup files; add the printed `export PATH=...` line yourself. In shim
mode (the program is called `gh`), every command goes through the same decision. Commands gh-live does not serve,
like `gh repo view`, `gh auth git-credential` or `gh pr create`, run the real gh with your arguments. The native gh-live
commands are not active in shim mode, so `gh status` is the real `gh status`.

Finding the real gh: `$GH_PATH` (gh sets it for extensions), then `$GH_LIVE_REAL_GH`, then the first `gh` on `PATH`
that is not this program. If it only finds itself, it prints `gh-live: cannot find real gh` and exits 1 rather than
calling itself. The handoff sets `GH_LIVE_ACTIVE=1` in the child's environment so nothing can loop.

## Following changes: `--follow` and the watch commands

`pr list`, `issue list` and `run list` take `--follow` (only in gh-live, `gh` has no such flag):

```sh
gh-live run list -R owner/name --follow
gh-live pr list -R owner/name --follow --json number,title,state
```

It prints the full list first, in the normal format. After that, one line per change:

- text: a marker, a tab, then the normal row. `+` a row that entered the list, `~` a row that changed, `-` a row that
  left it. A `-` line has the number or id only. A PR that is closed or merged leaves the open list, so it is printed once as `-`.
- `--json`: JSON Lines, `{"op":"snapshot|upsert|remove","item":{...}}`. The first list is one `snapshot` line per item.

Extra flags, `--follow` only: `--timeout SECONDS` (exit 124 when it runs out) and `--count N` (stop after N rows). Ctrl-C exits with 2, as `gh` does.

`run watch <id>` and `pr checks --watch` use the same machinery:

- `run watch` ends when the run completes. With `--exit-status` the exit code is 1 if it did not succeed. A run
  that is already finished prints `Run <name> (<id>) has already completed with '<conclusion>'` and ends.
- `pr checks --watch` ends when nothing is pending. Exit 1 if any check failed, otherwise 0. `--fail-fast` ends at
  the first failure.

**Deviation from `gh`:** `gh run watch` and `gh pr checks --watch` print the whole block again on every refresh.
gh-live prints the first block, the last block, and a new block only when something changed. (At the end gh prints the
checks table a second time, sorted again, so a finished PR is its table twice: gh-live does the same.) A script that counts
blocks will see fewer of them.

### How it stays correct

The hub is only a wake-up call, never the source of truth. gh-live fetches the list, subscribes to the hub, fetches
again after an event, and prints the difference between the two fetches. That makes lost, duplicated or reordered
events harmless: at worst there is one refetch that finds nothing new. Reconnects resume from the last event
seen, and a gap or reset in the hub's log (see `epoch` in the [protocol](protocol.md#hello)) triggers one refetch.

If the hub is not reachable, not configured, or the owner of the repo has no GitHub App on it, gh-live prints one
warning to stderr and polls with the intervals below. It never aborts because of the hub. A repo is subscribed to the
hub when its owner matches an `apps[].owner` in `~/.config/gh-live/config.json` (case-insensitive); other repos
poll. One-shot commands do not depend on this: they work for any github.com repo your token can read.

### How fresh it is (the staleness floor)

- A change that GitHub sends a webhook for (a PR opened, closed or pushed to, a labeled issue, a finished
  workflow, a new comment or review) shows up in about 1 to 3 seconds. GitHub's read side can lag behind its
  webhooks, so after an event that shows no difference gh-live refetches at +2 s and +4 s before it gives up.
- Everything else waits for the safety poll: 60 s for `pr list --follow` and `issue list --follow`, 10 s for
  `run list --follow`, `-i` (default 3 s, minimum 1) for `run watch`, `-i` (default 10 s) for `pr checks --watch`.
  While anything in the list is still pending (a queued or running workflow, a pending check, a PR whose
  mergeability is `UNKNOWN`) the poll is at most every 10 s. Edits, assignees and milestones count here
  unless the hub has the `touch` kind (below).
- After the first line is printed there is no falling back to `gh`. A failed refetch is retried with backoff; a
  rate limit (403, 429, `retry-after`) is waited out with one warning; five failures in a row print the error and exit 1.

Polling is paid from your token's rate limit: a GraphQL call costs 1 point of the 5000 per hour (the default
polls come to about 60 to 360 points an hour), and REST polls send `If-None-Match`, where a 304 is free.

## Switches

| Variable | Effect |
|---|---|
| `GH_LIVE_DISABLE=1` (or `GH_LIVE_FAST=0`) | Kill switch: run the real `gh` for everything, at once. |
| `GH_LIVE_TRACE=1` | Print the routing decision and the reason (`Tty`, `Owner`, `Flag`, `Gate`, `Http(404)`…) to stderr. The hub key and your token are never printed. |
| `GH_LIVE_EXPERIMENTAL=1` | Also serve formats that have not graduated yet. Meant for testing and comparing against `gh`. |
| `GH_LIVE_VERIFY=1` | Developer mode: run both `gh` and the fast path, compare, and return `gh`'s output. Differences are appended to `~/.cache/gh-live/verify.log`. |
| `GH_LIVE_REAL_GH=/path/to/gh` | Which `gh` to hand off to (after `GH_PATH`). |
| `GH_REPO`, `GH_HOST`, `GH_TOKEN`, `GITHUB_TOKEN` | Read like `gh` reads them. `GH_HOST` must be unset or `github.com`. |
| `GH_LIVE_NOW` | Fixes "now" for relative times. For tests. |
| `GH_LIVE_ACTIVE` | Set by gh-live on the handoff, to stop loops. Do not set it yourself. |

The token comes from `GH_TOKEN`, then `GITHUB_TOKEN`, then `gh auth token`, and only when a request is about to be made.
It is sent to api.github.com only.

## What is served by default

Each output format (for example `pr list` text, `pr list --json`, `run view` text) is its own switch. A format is
served by default only after a comparison run against the real `gh` (the same command on public repos and snomiao's
own, stdout and exit code identical byte for byte) has passed for it. The ones that go first:

- `pr list`, `issue list`, `run list`: text and `--json`
- `pr view`, `issue view`, `run view`: `--json` and text
- `pr checks`: text and `--json`

`run watch` and `pr checks --watch` match `gh` byte for byte on a run or a PR that is already finished, but they are
not on by default: while something is pending they print a block only when it changes (see the deviation above),
and a byte-for-byte comparison cannot show that to be the same. `--follow` follows as it passes.
A failed comparison switches only that format off again. To see whether a format is on in your build, run it with `GH_LIVE_TRACE=1`: a format that is still off reports
`Gate(<name>)` and runs `gh`. Output goldens come from `gh` 2.102.0.

## Hub changes that go with it

Two small, backward-compatible additions to the hub's WebSocket protocol, both optional for the CLI (it works
against a hub that does not have them):

- `hello.epoch`, so a client can tell that the hub's log was reset ([protocol](protocol.md#hello)).
- the opt-in `touch` event kind: edits, assignees, milestones and runs starting. With it, those show up in
  `--follow` within seconds instead of at the next poll. Default `tail`, `watch`, `wait`, `list` and MCP never see it
  ([protocol](protocol.md#touch)). Hubs get them by redeploying the Worker.

## Not in this version

`-q/--jq`, `-t/--template`, terminal output, search-backed filters (`-A`, `-l`, `-S`, closed or merged lists),
`pr view` and `pr checks` without an argument, `--comments`, logs, and the local cache that would answer in
milliseconds. Each of these runs `gh`.
