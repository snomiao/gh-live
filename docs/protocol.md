# Protocol

This page is the stream contract: anything that serves gh-live events (this hub, or another service that
reuses `gh-live/events`) should keep these shapes and this WebSocket protocol, so `gh-live` clients and agents work
against it unchanged.

The hub has three endpoints:
- `POST /github` takes GitHub's webhooks.
- `GET /github/stream` is a WebSocket for clients.
- `POST /mcp` serves MCP.

`GET /` is a health check. It shows the hub's version (also under the old name `ghwh`) and its stream protocol:

```json
{"gh-live":"0.4.0","ghwh":"0.4.0","protocol":1,"secrets":{"GITHUB_WEBHOOK_SECRET":true,"STREAM_KEY":true},"publicEvents":false,"features":["apps"]}
```

`features` lists optional hub abilities (`apps`: the hub can create and hold GitHub Apps). Clients ignore names they
do not know. Older hubs omit the field.

## Access

- **The stream key (`STREAM_KEY`)** gives access to every event.
- **Without a key** you get nothing, unless the hub runs with `PUBLIC_EVENTS=true`. Then keyless clients see
  events whose `private` is `false`, which GitHub sets only for public repos. Private and internal repos,
  org-level pings and events stored before `private` existed all count as private.
- **A wrong key** is always refused. It never falls back to public access.

## WebSocket: `wss://<hub>/github/stream`

The client sends one frame first. Leave `auth` out for keyless access:

```json
{"auth": "<STREAM_KEY>", "since": 0, "all": true}
```

- `since`: send events after this seq. Use 0 for everything kept, or your saved cursor. A huge number
  (2^53-1) means "only new events".
- `all`: `true` sends every kind. Without it you get only the classic set: `pr`
  opened/reopened/ready_for_review/converted_to_draft/closed, `issue` opened/reopened/closed, and `ping`.
  That keeps old clients working when new kinds are added.
- `touch` (optional): `true` also sends `touch` events (see [touch](#touch)). A hub that does not know the field
  ignores it. Listing `"touch"` in a `kinds` array in the first frame does the same; no other `kinds` filtering
  happens on the hub, so filter by kind on your side.

The hub then sends:

```json
{"type":"event","seq":41,"at":1797033600000,"event":{"kind":"pr","action":"opened","repo":"acme/app",…}}
{"type":"hello","last":57,"first":1,"more":false,"version":"0.4.0","protocol":1,"epoch":"3f9c1a07b2e84d5516aa90cd"}
{"type":"event","seq":58,"at":1797033660000,"event":{…}}
```

The events before `hello` are the replay; the ones after it arrive live. `at` is when the hub received the event
(unix milliseconds). It is the only time the hub keeps for every kind of event, and it lets a client ask for "the last
30 minutes": connect with `since: 0` and drop what is older. Hubs from before 0.4.2 do not send it.

### hello

- `last`: the newest seq on the hub.
- `first`: the oldest seq still kept (0 when empty). If the `since` you connected with is below
  `first - 1`, events were dropped before you read them: a real gap.
- `more`: `true` means the replay stopped at 500 events. Reconnect with `since` = the last seq you received.
  `false` means you have every event you can see through `last`, so set `since = max(since, last)`.
  Filtering is per client, so `last` can be above the last event you got.
- `last < since` means the hub's log was reset (for example, a new deployment). Start over from 0.
- `version`, `protocol`: see [Versions](#versions).
- `epoch`: a random id for this log, made once when the hub's storage is created and unchanged by reconnects,
  hibernation or redeploys. If it differs from the one you saw on an earlier connection, the log was reset even
  if its seqs have since grown past your cursor (where `last < since` cannot see it): treat everything you hold
  as stale and start over. Hubs from before 0.5 do not send it, so a missing `epoch` means "cannot tell".

The client can send `ping` (text) at any time and the hub answers `pong`; send one every 30s or so to keep
proxies from closing the socket. Close codes:
- 4001: unauthorized, or no first frame within 5s.
- 1013: too many keyless clients right now.

### Versions

The hub and its clients say which version they run when they connect:
- **The client** may send `User-Agent: gh-live/<version>` with the WebSocket request; `gh-live` does. The hub
  takes requests with or without it.
- **The hub** answers with its gh-live version and its stream protocol, in the 101 response's headers
  (`x-gh-live-version`, `x-gh-live-protocol`) and in `hello` (`version`, `protocol`). A client sees the
  headers before any event, and `hello` even where a proxy drops headers. Hubs older than these fields send
  neither; they speak protocol 1.

`protocol` is one number, raised whenever behaviour on the wire changes. **Upgrade the hub first:** a hub keeps
serving older clients. `gh-live` says on stderr, once per run, which side to update:
- the hub, when it speaks an older protocol, or is older than the oldest hub this CLI works with
  (`gh-live setup --deploy` redeploys it);
- itself, when the hub runs a newer version.

## MCP: `POST https://<hub>/mcp`

This is the Streamable HTTP transport with JSON responses and no sessions. Send
`Authorization: Bearer <STREAM_KEY>`, or no header for public-only access.

- **`wait_events {since?, repos?, kinds?, actions?, limit?=20, timeout_s?=25 (max 55)}`** returns as soon as
  an event after `since` matches, or an empty list at the timeout. Without `since`, it starts from now.
- **`list_events {since?=0, repos?, kinds?, actions?, limit?=50 (max 200)}`** returns the newest matching
  events, oldest first.

Both return `{events: [{seq, …event}], next_since, last, first}`. Pass `next_since` back as `since` and you
see every event exactly once.
- `repos` takes `owner/name` or `owner/*`.
- `kinds` defaults to every kind except `ping`. `touch` is not offered here and never returned, even if asked for.

## Events

Every event has these fields:

| field | |
|---|---|
| `kind` | `pr`, `issue`, `comment`, `review`, `check`, `push`, `ping`, `install`, and `touch` (opt-in) |
| `action` | see each kind |
| `repo` | `owner/name`; `owner/*` for an org hook's ping and for `install` |
| `private` | `false` only when GitHub said the repo is public |
| `sender` | the GitHub login whose action triggered the event |

**`pr`** (`pull_request`): action is opened, reopened, ready_for_review, converted_to_draft, closed,
synchronize (new commits), labeled or unlabeled.
- `number`, `title`, `url`, `author`
- `draft`, `merged`
- `base`: the target branch
- `head`: `owner:branch`
- `sha`: the head commit
- `label`: labeled/unlabeled only

**`issue`** (`issues`, PRs excluded): action is opened, reopened, closed, labeled or unlabeled.
- `number`, `title`, `url`, `author`
- `reason`: why it was closed (completed, not_planned, …)
- `label`

**`comment`** (`issue_comment`, `pull_request_review_comment`): action is created.
- `on`: `issue` or `pr`
- `number`, `title`
- `url`: the comment
- `author`
- `body`: the first 1000 characters
- `path`: inline review comments only

**`review`** (`pull_request_review`): action is submitted.
- `number`, `title`
- `url`: the review
- `author`
- `state`: approved, changes_requested or commented
- `body`: 1000 characters

**`check`** (`check_suite`, `workflow_run`): action is completed.
- `source`: `check_suite` or `workflow_run`
- `name`: the workflow name, or the app name for a check suite
- `conclusion`: success, failure, cancelled, …
- `branch`, `sha`
- `prs`: PR numbers; empty for forks
- `url`, `author`
- `trigger`: workflow_run only (push, pull_request, schedule, …)

With GitHub Actions, one run produces both a check_suite and a workflow_run event. Filter on `source` if you
only want one.

**`push`** (`push`, default branch only; branch deletions are dropped): action is pushed.
- `branch`, `sha`, `before`
- `commits`: how many
- `message`: the head commit's first line
- `forced`
- `url`: compare link
- `author`: the pusher

**`ping`**: action is ping, plus `hookId`. GitHub sends one when a hook is created or pinged.

**`install`** (`installation`, `installation_repositories`; only from a GitHub App the hub holds): action is
created, deleted, suspend, unsuspend, new_permissions_accepted, added or removed. `repo` is `owner/*`, the
account the app is installed on, and `private` is always true.
- `app`: the app's slug
- `installation`: the installation id
- `selection`: `all` (every repo, new ones included) or `selected`
- `repos`: the repos the action is about (all of them for created/deleted, the added or removed ones otherwise), at most 100
- `count`: how many there were

**`touch`** (opt-in; `pull_request`, `issues`, `issue_comment`, `pull_request_review_comment`,
`pull_request_review`, `workflow_run`): "something about this item changed". It exists so a client that mirrors
GitHub state (the `gh-live pr list --follow` family) knows when to refetch. It carries no content.
- Delivery: only to a WebSocket client whose first frame has `"touch": true` (or `"touch"` in `kinds`). It is never
  sent to default clients, `gh-live tail`/`watch`/`wait`/`list`, or MCP. A keyless client with the opt-in still
  gets only public repos' touches. Touch events take seqs in the same 1000-event log as every other event.
- `item`: `pr`, `issue`, `run`, `comment` or `review`
- `action`: for `pr`: edited, assigned, unassigned, review_requested, review_request_removed, milestoned,
  demilestoned, auto_merge_enabled, auto_merge_disabled, locked, unlocked. For `issue`: edited, assigned,
  unassigned, milestoned, demilestoned, typed, untyped, pinned, unpinned, transferred, deleted, locked, unlocked.
  For `comment`: edited, deleted. For `review`: edited, dismissed. For `run`: requested, in_progress
- `number`: the PR or issue (for a comment or review, the one it belongs to). Not set for runs
- `id`: the comment, review or run id, when GitHub sent one
- `updated_at`: the item's own `updated_at` from the payload (the review's `submitted_at` if that is all there is),
  when present. Compare it with what you fetched to tell a stale read from an up-to-date one
- `on`: `issue` or `pr`, for comments
- `attempt`, `status`, `name`, `branch`, `sha`, `url`: runs only (`url` is the run's page)

Titles are cut at 300 characters and bodies at 1000. Everything else stays at GitHub: use `url`, or the API.
