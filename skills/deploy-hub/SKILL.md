---
name: deploy-hub
description: Deploy or update a gh-live hub (the Cloudflare Worker) from this repo, hook GitHub repos to it, and verify events arrive. Use when asked to deploy, redeploy, update, or check the hub, or to hook a repo/org.
---

# Deploy the gh-live hub

This works for people and for agents. Every step is one command with a check after it. Don't go on until the check passes.
The setup wizard (`setup/setup.ts`) does the work. These steps run it without prompts so they're the same
every time. To do it all by hand instead, see [docs/manual-setup.md](../../docs/manual-setup.md).

## 0. Prerequisites

```sh
bun install                                  # from the repo root
bun test                                     # the Worker and setup tests must pass before a deploy
gh auth status                               # needed to hook repos (admin on them; orgs need -s admin:org_hook)
```

Cloudflare auth, one of these:
- **Browser available:** `cd worker && npx wrangler login`
- **Headless / agent:** `export CLOUDFLARE_API_TOKEN=…` (template "Edit Cloudflare Workers"; add Zone → DNS → Edit
  for a custom domain) and `export CLOUDFLARE_ACCOUNT_ID=…` if the token can see more than one account.

Check: `cd worker && npx wrangler whoami` prints the account.

> **Agents:** if neither works, stop and ask the human to run `wrangler login` or provide a token. Never
> make up an account, and never paste a token into a commit, a log, or an issue.

## 1. Deploy (or redeploy)

```sh
bun setup/setup.ts --deploy --name gh-live --workers-dev --no-public
#   custom domain instead:   --domain hooks.example.com   (its DNS must be on the same Cloudflare account)
#   serve public repos' events without a key:   --public
```

- A first deploy generates the stream key and webhook secret. It stores them in `~/.config/gh-live/config.json`
  (mode 0600) and sets them as Worker secrets.
- A redeploy reuses the secrets in that file, so clients and hooks keep working. Redeploy from the machine
  that holds the config, or copy the file there first.
- **First Worker on the account:** open dash.cloudflare.com → Workers & Pages once to pick a `workers.dev`
  subdomain. Deploys fail until you do.

Check:
```sh
curl -s https://<hub>/                       # JSON shows "STREAM_KEY":true and "GITHUB_WEBHOOK_SECRET":true
```
A new custom domain can take a few minutes for DNS and the certificate. Retry the curl; don't redeploy.

## 2. Send events to it

**A whole account or org: a GitHub App (preferred).** One app per owner. The hub creates it, keeps its
private key in its Durable Object, and retries failed deliveries every 5 minutes, so no machine has to stay online.

```sh
GH_LIVE_BROWSER="rech --profile <profile> open" bun setup/setup.ts https://github.com/OWNER
```

Setup opens the hub's `/app/new` page, which posts a prefilled app to GitHub. The human clicks **Create GitHub
App**, then picks repos ("All repositories" covers new ones too) and clicks **Install**. Setup waits up to 20
minutes for the `install` event to reach the hub. Agents: start it in the background, tell the human those two
clicks, and let it finish on its own. `GH_LIVE_BROWSER=none` only prints the URL.

**Single repos, or no browser: webhooks.**

```sh
bun setup/setup.ts --repo OWNER/NAME         # one repo; repeat --repo for more
bun setup/setup.ts --repo ORG                # a whole org (bare name; needs gh auth refresh -s admin:org_hook)
```

The wizard creates each hook, pings it, and waits for the ping to reach the hub.

Check:
```sh
bun setup/setup.ts --doctor                  # the hub, every recorded hook and every app
gh-live tail --kind ping --text                 # or watch pings arrive live
```

If a ping doesn't arrive, look at the hook's Recent Deliveries on GitHub:
- **401:** the secret doesn't match.
- **404:** the URL must end in `/github`.
- **500:** the hub has no webhook secret.
- **Connection error:** DNS or the certificate isn't ready yet.

## 3. Connect other machines

```sh
bunx gh-live setup --connect https://<hub> --key <stream key>
gh-live status
```

## Done when

- `curl https://<hub>/` shows both secrets set.
- `--doctor` reports every hook healthy.
- A real event shows up in `gh-live list --limit 5 --text`. For example, comment on an issue in a hooked repo.

Report the hub URL and the hooked repos. Don't report the key or the secret.
