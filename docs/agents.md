# Using gh-live from agents

The CLI gets its hub URL and key from `~/.config/gh-live/config.json`, which `gh-live setup` writes. You can set
`GH_LIVE_URL` and `GH_LIVE_KEY` instead. Pick the pattern your agent can run.

## Agents with a streaming tool (Claude Code's Monitor, `tail -f`-style tools)

Run `tail` as a long-lived command. Each line is one JSON event, so the agent wakes per event:

```sh
gh-live tail --repo acme/app --kind pr --kind check --state ~/.gh-live/acme-app
```

With `--state`, a restarted `tail` resumes where it left off instead of starting from now.

## Agents that take messages on stdin

`watch` is `tail` with repos as arguments and readable lines by default, which suits piping into an agent:

```sh
gh-live watch https://github.com/acme/app | ay send . --stdin --lines
```

Each line is one event, `[seq] repo#number kind action … url`, flushed as it arrives. Use `--json` for JSON
lines and `--state FILE` to resume after a restart. If the reader exits, `watch` exits with code 141 and
`--state` stays at the last event that was written.

## Agents that run one command at a time (pi, simple tool loops)

`wait` blocks until the next matching event, prints it and exits:
- exit 0: event printed
- exit 124: timeout, nothing new
- exit 2: bad key

With `--state`, each call continues after the last event the previous call printed, so a loop never misses
or repeats one:

```sh
gh-live wait --state ~/.gh-live/my-agent --repo acme/app -t 600
```

A prompt that works:

> Loop: run `gh-live wait --state ~/.gh-live/reviewer --repo acme/app --kind pr --kind comment -t 600`.
> On exit 124 just run it again. For each event, read the PR at its `url` and act. Then run it again.

Keep `-t` below your tool's command timeout. Use `-n 10` to take up to 10 events at once, after waiting
for the first.

## MCP clients

Add `https://<hub>/mcp` as a remote (HTTP) MCP server with the header `Authorization: Bearer <key>`:

```sh
claude mcp add --transport http gh-live https://hooks.example.com/mcp \
  --header "Authorization: Bearer $(node -p "require(process.env.HOME + '/.config/gh-live/config.json').key")"
```

The server tells the model how to use it: call `wait_events` in a loop and pass `next_since` back as `since`.
`list_events` answers "what happened recently?".

## Scripts

```sh
gh-live tail --kind check | jq -r 'select(.conclusion=="failure") | "\(.repo) \(.name) failed: \(.url)"'
gh-live list --repo 'acme/*' --kind pr --action opened --limit 20 --text
```

Any language can speak the WebSocket directly; it's a single frame to subscribe ([protocol](protocol.md)).

## Following GitHub state (not events)

If the agent wants "the current list of PRs / runs, kept up to date" rather than a stream of events, the
`gh`-compatible commands do that with the same hub underneath:

```sh
gh-live run list -R acme/app --follow --json databaseId,status,conclusion   # JSON Lines: snapshot, then upsert/remove
gh-live run watch 123456 -R acme/app --exit-status                          # returns when the run is done, exit 1 if it failed
```

Anything these do not serve runs the real `gh`, so they are safe to use in place of it. Details:
[gh-compat.md](gh-compat.md). They subscribe to the hub's opt-in `touch` kind themselves; `tail`, `watch`, `wait` and
MCP never include `touch` events, so an agent waiting on those does not wake on edits.

## Many machines

Every client gets every event it's allowed to see, and each keeps its own cursor. Run `gh-live` on as many
machines as you like. If several of them act on the same events (comment, merge, notify), have them coordinate:
- give one machine the job of reacting and let the others only read, or
- split the work with `--repo` filters.

Setting up another machine is just `bunx gh-live setup --connect https://<hub>` plus the key.
