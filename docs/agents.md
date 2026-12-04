# Using ghwh from agents

The CLI gets its hub URL and key from `~/.config/ghwh/config.json`, which `ghwh setup` writes. You can set
`GHWH_URL` and `GHWH_KEY` instead. Pick the pattern your agent can run.

## Agents with a streaming tool (Claude Code's Monitor, `tail -f`-style tools)

Run `tail` as a long-lived command. Each line is one JSON event, so the agent wakes per event:

```sh
ghwh tail --repo acme/app --kind pr --kind check --state ~/.ghwh/acme-app
```

With `--state`, a restarted `tail` resumes where it left off instead of starting from now.

## Agents that run one command at a time (pi, simple tool loops)

`wait` blocks until the next matching event, prints it and exits:
- exit 0: event printed
- exit 124: timeout, nothing new
- exit 2: bad key

With `--state`, each call continues after the last event the previous call printed, so a loop never misses
or repeats one:

```sh
ghwh wait --state ~/.ghwh/my-agent --repo acme/app -t 600
```

A prompt that works:

> Loop: run `ghwh wait --state ~/.ghwh/reviewer --repo acme/app --kind pr --kind comment -t 600`.
> On exit 124 just run it again. For each event, read the PR at its `url` and act. Then run it again.

Keep `-t` below your tool's command timeout. Use `-n 10` to take up to 10 events at once, after waiting
for the first.

## MCP clients

Add `https://<hub>/mcp` as a remote (HTTP) MCP server with the header `Authorization: Bearer <key>`:

```sh
claude mcp add --transport http ghwh https://hooks.example.com/mcp \
  --header "Authorization: Bearer $(node -p "require(process.env.HOME + '/.config/ghwh/config.json').key")"
```

The server tells the model how to use it: call `wait_events` in a loop and pass `next_since` back as `since`.
`list_events` answers "what happened recently?".

## Scripts

```sh
ghwh tail --kind check | jq -r 'select(.conclusion=="failure") | "\(.repo) \(.name) failed: \(.url)"'
ghwh list --repo 'acme/*' --kind pr --action opened --limit 20 --text
```

Any language can speak the WebSocket directly; it's a single frame to subscribe ([protocol](protocol.md)).

## Many machines

Every client gets every event it's allowed to see, and each keeps its own cursor. Run `ghwh` on as many
machines as you like. If several of them act on the same events (comment, merge, notify), have them coordinate:
- give one machine the job of reacting and let the others only read, or
- split the work with `--repo` filters.

Setting up another machine is just `bunx ghwh setup --connect https://<hub>` plus the key.
