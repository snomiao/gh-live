# gh-live: GitHub webhooks for agents

> Formerly **ghwh** (repo `snomiao/github-webhooks`). The `ghwh` command, `GHWH_*` variables and `~/.config/ghwh/config.json`
> still work; see [Renamed from ghwh](#renamed-from-ghwh).

GitHub events (PRs, issues, comments, reviews, CI results, pushes) reach your agents and scripts within
seconds, on any machine, with no open port. That includes laptops behind NAT, headless VPSes and a whole
swarm of them at once.

```
GitHub ──webhook──▶ your hub (Cloudflare Worker + Durable Object) ──▶ gh-live tail / gh-live wait   (WebSocket)
                       signature check, last 1000 events, seq          └▶ any MCP client        (POST /mcp)
```

- **You run your own hub.** It's a small Worker on your Cloudflare account; the free plan is enough. There is
  no shared service and no default domain. `bunx gh-live setup` deploys it and hooks your repos.
- **Every client reads the same ordered log.** Each event has an increasing `seq`. Clients resume from
  their last seq after a restart or disconnect, so nothing is missed. The hub keeps the last 1000 events.
- **For agents.** Clients can be a CLI that prints JSON lines (`tail` for streaming tools, `wait` for agents that
  can only run a command and read the result), an MCP endpoint (`wait_events` long-polls), or the raw WebSocket.
- **Private by default.** Without the stream key you get nothing. Optionally, the hub can serve public repos' events without a key.

## Quick start

```sh
bunx gh-live setup          # or: npx gh-live setup
```

The wizard checks every step and offers fixes until events actually arrive:

1. **Cloudflare login:** in the browser, or with a pasted API token on servers without one.
2. **Deploy:** the Worker, on `*.workers.dev` or on your own domain (`hooks.example.com`).
3. **Secrets:** it generates the webhook secret and the stream key and stores them in `~/.config/gh-live/config.json` (0600).
4. **Sources:** paste what should send events:
   - **An account or org** (`https://github.com/me`): the hub creates a GitHub App for it. You click **Create**, pick repos
     ("All repositories" includes future ones), and click **Install**. The hub keeps the app's private key and retries failed
     deliveries every 5 minutes, so events lost while the hub was down still arrive and no client machine needs the key.
     Change which repos it covers any time in GitHub's settings.
   - **A repo** (`https://github.com/me/app`): a webhook, added through `gh`, pinged, and checked until the ping reaches the hub.

```sh
bunx gh-live setup https://github.com/me                  # paste URLs; setup works out what each one is
bunx gh-live setup https://dash.cloudflare.com/<account>  # deploy into that Cloudflare account
bunx gh-live setup https://hooks.example.com              # connect to that hub (or deploy one there)
```

Then:

```sh
gh-live watch owner/name                         # watch a repo's events live, one line each
gh-live tail --text                              # watch every repo's events
gh-live tail --since=-30m --text                  # what happened in the last 30 minutes, then keep watching (also 2h, 1d, 2026-12-12T09:00:00Z, or an event number)
gh-live tail --last 3 --text                      # the newest 3 events, a line saying how many older ones there are, then keep watching
gh-live wait --state ~/.gh-live/my-agent -t 600  # block until the next event; exit 124 on timeout
gh-live list --kind check --limit 5              # recent CI results
```

`--since` with an age or a time needs a hub that sends each event's receive time (this version's hub does; redeploy an older one with `gh-live setup --deploy`).
Against an older hub it says so once and shows everything the hub kept, at most its last 1000 events, not a strict time window. `--last N` works on any hub.

Install the CLI with `npm i -g gh-live` or `bun add -g gh-live`, which pull in a prebuilt binary, with `cargo install gh-live`,
or as a GitHub CLI extension: `gh extension install snomiao/gh-live`, then `gh live tail`.

The npm launcher uses Bun when installed. On a Node-only machine its install script selects Node and starts the same Rust binary. On a Node-only machine, `npm i -g --ignore-scripts gh-live` leaves the launcher pointing to Bun, so even native commands fail to start. Reinstall with scripts enabled. For pnpm installations that block scripts, approve the install script for `gh-live`. Both `gh-live` and `ghwh` run the native commands. The `setup` wizard and the `gh-live/events` library ship with the main npm package.
Other machines only need `bunx gh-live setup --connect https://hooks.example.com` and the stream key.

## Use it from agents

| Agent can… | Use |
|---|---|
| take messages on stdin (e.g. `ay send . --stdin --lines`) | `gh-live watch <repo> \| …` |
| run a command and react to each output line (Claude Code's Monitor tool, `tail -f`-style tools) | `gh-live tail --repo owner/name` |
| only run a command and read its result (pi, simple tool loops, cron) | `gh-live wait --state FILE -t 600` in a loop |
| speak MCP | `https://<hub>/mcp`, tools `wait_events` and `list_events` |
| anything else | the WebSocket at `wss://<hub>/github/stream` ([protocol](docs/protocol.md)) |

```sh
# Claude Code: add the hub as an MCP server
claude mcp add --transport http gh-live https://hooks.example.com/mcp \
  --header "Authorization: Bearer $(node -p 'require(process.env.HOME+"/.config/gh-live/config.json").key')"
```

Pipe a repo's events straight into an agent, one message per event:

```sh
gh-live watch https://github.com/owner/name | ay send . --stdin --lines
gh-live watch owner/name owner/other --kind pr --kind check --state ~/.gh-live/my-agent | …   # fewer kinds, resumable
```

`watch` takes repos as `owner/name`, `owner/*`, `owner` (all its repos), a GitHub URL (`.git`, `/pull/3` and
the like are ignored) or `git@github.com:owner/name.git`, and every `tail` flag. Without `--kind` it sends all
kinds (PRs, issues, comments, reviews, checks, pushes). Each event is one readable line that keeps the seq, kind,
repo, number and link, e.g. `[42] owner/name#3 pr opened "Fix login" by alice https://github.com/owner/name/pull/3`;
add `--json` for JSON lines. Lines are flushed as they arrive. When the reader exits, `watch` exits with 141, and
`--state` only records events that were written.

More, including prompts that work: [docs/agents.md](docs/agents.md).

## Work with other tools

Every `gh-live` command writes one event per line and exits cleanly when the reader goes away, so it composes with
the usual shell tools. The examples below use `snolab/lianki`, `snomiao/agent-yes` and `snomiao/gh-live`; swap in your own repos.

### Put an agent on call: `| ay send` (agent-yes)

Start the agent once, and tell it what the lines mean and how far it may go:

```sh
ay codex -- "You are on call for my GitHub repos. Messages from gh-live arrive here, one per event, like:
[42] snomiao/gh-live#3 pr opened \"Fix login\" by alice https://github.com/snomiao/gh-live/pull/3
For each one: a new or updated PR -> review it and tell me what you found; an issue -> triage it and
propose a fix; a comment or review that asks me something -> read the thread and draft the reply.
Do not post to GitHub, push or merge until I say so. Answer each message in one line."
```

Then pipe the events in, from the agent's directory (`.` finds the agent running there; `ay ls` shows the others):

```sh
gh-live watch snolab/lianki snomiao/agent-yes snomiao/gh-live --kind pr --kind issue --kind comment --last 3 \
  | ay send . --stdin --lines --remark 'Source: gh-live'
```

`ay send` batches lines that arrive close together and sends each batch as one message. Add `--state ~/.gh-live/oncall` to
`watch` so a restart resumes where it stopped instead of replaying or skipping events. `--last 3` starts with the newest three
events and a line such as `gh-live: showing the last 3 of 77 matching events`, which keeps the agent's context small and tells it there is more;
`--since=-2h` starts with a time window instead. Once you trust the agent, change the prompt from "draft" to "post": it is the prompt, not
`gh-live`, that decides what the agent may do, and `gh-live` only reads.

### Or ask the agent to feed itself

An agent running under agent-yes can start the pipe itself. Its own pid is in `$AGENT_YES_PID`, and `--force` lets it send to itself
(`ay send` refuses that otherwise):

```sh
ay codex "run 'gh-live tail --last 3 --text | ay send \"\$AGENT_YES_PID\" --force --stdin --lines --remark \"Source: gh-live\"' in the background, then explain each message as it arrives"
```

`tail` follows by itself (there is no `-f`), and `--stdin --lines` is what lets a never-ending pipe through. `$AGENT_YES_PID` can be
stale in a Claude Code session (check `kill -0 "$AGENT_YES_PID"`); there, use the Monitor tool (it stops after 30 minutes, so re-arm it) or a
background `gh-live wait --state FILE -t 600` loop instead. The
[`watch-github` skill](skills/watch-github/SKILL.md) teaches an agent this and the other ways to read events.

### Skip your own events

Your agent acts as you, so its comments come back as events. Drop them before they reach it:

```sh
gh-live watch snolab/lianki snomiao/agent-yes snomiao/gh-live --kind pr --kind issue --kind comment --json \
  | jq -c --unbuffered 'select(.sender != "snomiao")' \
  | ay send . --stdin --lines
```

### Failed CI to your terminal, with the log

```sh
gh-live tail --repo snomiao/agent-yes --repo snomiao/gh-live --kind check --action completed \
  | jq -r --unbuffered 'select(.conclusion == "failure" and .source == "workflow_run") | "\(.repo) \(.url | split("/") | last)"' \
  | while read -r repo run; do echo "== $repo run $run"; gh run view "$run" -R "$repo" --log-failed | tail -20; done
```

### Forward to chat, a webhook, or any program

```sh
gh-live watch snolab/lianki --kind issue --kind comment --json \
  | jq -c --unbuffered '{text: "\(.repo) \(.kind) \(.action) by \(.sender): \(.url)"}' \
  | while read -r msg; do curl -s -X POST -H 'content-type: application/json' -d "$msg" "$CHAT_WEBHOOK_URL" >/dev/null; done
```

Any tool that reads lines works the same way. `gh-live list --since 2h --text` gives a one-off summary, `gh-live wait` blocks for one
event inside a script, and the [MCP endpoint](docs/agents.md#mcp-clients) suits agents that speak MCP instead of reading a pipe.

## Fast `gh` commands

`gh-live` also answers a few read-only `gh` commands itself, with the same output and fewer round trips:
`pr list|view|checks`, `issue list|view` and `run list|view|watch`. Anything it is not sure about runs the real
`gh` with your exact arguments.

```sh
gh-live pr list -R owner/name                    # same bytes as `gh pr list`, from one request
gh-live run list -R owner/name --follow          # the list, then a +/~/- line per change, woken by the hub
gh live pr checks 123                            # as a gh extension
gh-live shim install                             # then plain `gh pr list` goes through it too
GH_LIVE_DISABLE=1 gh pr list                     # kill switch: always the real gh
```

What is served, what is handed to `gh`, the shim, `--follow`, how fresh it is, one deviation from `gh` (watch
commands reprint a block only when it changed) and the switches `GH_LIVE_DISABLE`, `GH_LIVE_TRACE`,
`GH_LIVE_EXPERIMENTAL` and `GH_LIVE_VERIFY`: [docs/gh-compat.md](docs/gh-compat.md).

## Events

Every event has `seq`, `kind`, `action`, `repo`, `private` and `sender`, plus fields for its kind:

| kind | actions | from GitHub event |
|---|---|---|
| `pr` | opened, reopened, ready_for_review, converted_to_draft, closed, synchronize, labeled, unlabeled | `pull_request` |
| `issue` | opened, reopened, closed, labeled, unlabeled | `issues` |
| `comment` | created | `issue_comment`, `pull_request_review_comment` |
| `review` | submitted | `pull_request_review` |
| `check` | completed | `check_suite`, `workflow_run` |
| `push` | pushed (default branch only) | `push` |
| `ping` | ping | `ping` (when a hook is created or pinged) |
| `install` | created, deleted, suspend, unsuspend, new_permissions_accepted, added, removed | `installation`, `installation_repositories` (GitHub Apps) |
| `touch` (opt-in) | edited, assigned, milestoned, review_requested, in_progress, … | the same GitHub events: "this item changed", see below |

```json
{"seq":42,"kind":"check","action":"completed","repo":"acme/app","private":false,"sender":"alice","source":"workflow_run",
 "name":"CI","conclusion":"failure","branch":"fix-login","sha":"9f2c…","prs":[17],"url":"https://github.com/acme/app/actions/runs/…","author":"alice","trigger":"pull_request"}
```

Field by field: [docs/protocol.md](docs/protocol.md).

`touch` is for clients that mirror GitHub state, such as `gh-live pr list --follow`: an edit, an assignee, a
milestone or a run starting says "refetch this", with no content. It is sent only to a WebSocket client that asks
for it (`"touch": true` in its first frame). `tail`, `watch`, `wait`, `list` and MCP never include it. The `hello`
frame carries an `epoch`, an id for the hub's log that changes if the log is reset
([docs/protocol.md](docs/protocol.md#hello)).

### Use the normalizer in your own code

The signature check, the event summary and the filters are a library, so another hub or relay can produce
exactly these events:

```ts
import { verifyGithubSignature, summarize, matches, type HookEvent } from "gh-live/events";

if (!(await verifyGithubSignature(secret, req.headers.get("x-hub-signature-256"), body))) return new Response("bad signature", { status: 401 });
const ev = summarize(req.headers.get("x-github-event"), JSON.parse(new TextDecoder().decode(body)));   // null: an event or action gh-live drops
if (ev && matches({ repos: ["acme/*"], kinds: ["pr", "check"] }, ev)) { /* store, stream */ }
```

It has no dependencies and no Worker APIs, only Web Crypto. TypeScript, Bun and Workers get the source; Node gets `dist/events.mjs`.

## Without the wizard

You can do everything setup does by hand with wrangler and the GitHub UI: [docs/manual-setup.md](docs/manual-setup.md).
That page also covers custom domains, org-wide hooks, using a GitHub App instead of per-repo hooks, and
rotating keys.

Deploying or updating the hub from a checkout of this repo, step by step with a check after each one: [skills/deploy-hub/SKILL.md](skills/deploy-hub/SKILL.md). Claude Code also loads it as the `deploy-hub` skill.

This repo ships two agent skills, `deploy-hub` and [`watch-github`](skills/watch-github/SKILL.md) (how an agent watches GitHub events and
explains or acts on them). Install them into Claude Code, Codex, Cursor and the other agents that read skills with
[Vercel's skills CLI](https://github.com/vercel-labs/skills):

```sh
bunx skills add snomiao/gh-live                    # both, interactively
bunx skills add snomiao/gh-live -s watch-github    # just one
```

## Updates

A global install (`npm i -g gh-live`, `bun add -g gh-live`, `pnpm add -g gh-live`) asks the npm registry for a newer
version at most once a day, in the background, so no command waits for it. When one is out, gh-live says so on stderr,
only when stderr is a terminal, once per check, with the command for the package manager that installed it:

```
gh-live 0.5.0 is available (this is 0.4.0). Update: npm install -g gh-live@latest
(GH_LIVE_UPDATES=off turns these notices off.)
```

The notice follows a command's output. `tail`, `watch` and `wait` can run for hours, so they don't hold it until they
exit: they show it once, a few seconds in, when the day's check has answered. It goes to stderr, never into the events
on stdout.

```sh
gh-live upgrade                 # update with the package manager that installed this copy
gh-live upgrade --check         # only say whether there is a newer version
gh-live upgrade --to 0.5.0      # a version or an npm dist-tag instead of the latest
```

- `GH_LIVE_UPDATES=off|notify|auto` picks what happens; `notify` is the default. `auto` also installs the update in
  the background, and the new version runs from the next start.
- `GH_LIVE_NO_UPDATE_NOTIFIER=1` or `NO_UPDATE_NOTIFIER=1` turns it off.
- It is off in CI (when `CI` is set), when `NODE_ENV=test`, and under `sudo`.
- A copy that isn't a global install (a project's dependency, `npx`, `bunx`, a checkout) gets no notice and is never
  touched: there the project's lockfile decides. `gh-live upgrade` leaves it alone and says how to update it.
- The same goes for `cargo install gh-live` and the GitHub CLI extension: no notices, and `gh-live upgrade` (or
  `gh live upgrade`) says what updates them: `cargo install gh-live`, or `gh extension upgrade live`.

`ghwh` is the same program: its notices and `ghwh upgrade` are about the package gh-live. Each installed copy keeps its
last check in `~/.cache/gh-live/update-check-<id>.txt` (`%LOCALAPPDATA%\gh-live\` on Windows). The registry is told the
package name and the version that runs, nothing else. The check and any install run in that directory with only the
variables they need, so a project's `.env` never reaches them. The levels and the rules behind them:
[docs/updates.md](https://github.com/snomiao/rustify/blob/main/docs/updates.md).

**Hub and CLI versions: upgrade the hub first.** A hub keeps serving older CLIs. It tells each CLI its version when the
CLI connects, and the CLI says on stderr, once per run, which side to update: the hub when it is too old for this CLI
(`gh-live setup --deploy` redeploys it), or the CLI when the hub is newer (`gh-live upgrade`). A hub deployed before
this check reports no version there, and gets no such line. The hub's version is in its health check,
`curl -s https://hooks.example.com/` (the `"gh-live"` field), and `bunx gh-live setup --doctor` shows it.

## Renamed from ghwh

gh-live was published as `ghwh` up to 0.2.1. Nothing you already have stops working:

- **Command:** the npm package installs both `gh-live` and `ghwh`. `cargo install gh-live` installs only `gh-live`.
- **Config:** `~/.config/gh-live/config.json`. If only the old `~/.config/ghwh/config.json` exists, it is used.
- **Environment:** `GH_LIVE_URL`, `GH_LIVE_KEY`, `GH_LIVE_CONFIG`, … The old `GHWH_*` names are read when the new ones are unset.
- **Hubs:** a hub deployed by ghwh keeps its Worker name, secrets and events. Redeploying with `gh-live setup` keeps them too.
  Its health JSON has the version under both `"gh-live"` and the old `"ghwh"`.
- **Packages:** the `ghwh` npm package is deprecated and points here; the `ghwh` crate's last release says the same.

## Cost and limits

- **Cost:** one Worker and one Durable Object (SQLite). Typical webhook volume fits Cloudflare's free plan. WebSocket clients hibernate while idle.
- **Retention:** the hub keeps the last 1000 events. A client that stays offline past that sees a gap (`first` in [hello](docs/protocol.md#hello)).
- **Size:** comment and review bodies are cut at 1000 characters and titles at 300. Use `url` or the GitHub API for the full text.

## Develop

```sh
bun install
bun run test                  # bun tests (worker, setup, launcher) + cargo test
bun run dev                   # wrangler dev on localhost:8787 (put secrets in worker/.dev.vars)
bun setup/setup.ts --help     # the wizard from source
bun run build                 # npm packages into npm/dist
```

Releases: push a `v*` tag. CI builds the binaries, publishes the npm packages and the crate, and attaches the
binaries to a GitHub release ([.github/workflows/release.yml](.github/workflows/release.yml)).

MIT
