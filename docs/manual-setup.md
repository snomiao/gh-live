# Manual setup

This page does by hand everything `bunx gh-live setup` does, so you can see each piece or automate it your own
way. You need a Cloudflare account (the free plan is enough) and admin rights on the repos you want to hook.

## 1. Deploy the Worker

```sh
git clone https://github.com/snomiao/gh-live && cd github-webhooks
bun install                       # or npm install
cd worker
npx wrangler login                # or: export CLOUDFLARE_API_TOKEN=… (template "Edit Cloudflare Workers")
```

Edit `worker/wrangler.toml`:
- `name`: the Worker's name. The URL becomes `https://<name>.<your-subdomain>.workers.dev`.
- `PUBLIC_EVENTS`: `"true"` serves public repos' events without a key; anyone with the URL can read those.
  Private repos always need the key.

Then deploy and set the two secrets:
- `GITHUB_WEBHOOK_SECRET`: GitHub signs deliveries with it.
- `STREAM_KEY`: clients use it to read events.

`wrangler secret put` can't show a value again, so keep them in the config file the CLI reads:

```sh
npx wrangler deploy               # prints the URL: https://<name>.<subdomain>.workers.dev
mkdir -p ~/.config/gh-live && umask 077
WEBHOOK_SECRET=$(openssl rand -hex 32); KEY=$(openssl rand -hex 32)
echo "$WEBHOOK_SECRET" | npx wrangler secret put GITHUB_WEBHOOK_SECRET
echo "$KEY" | npx wrangler secret put STREAM_KEY
printf '{"url":"%s","key":"%s","webhookSecret":"%s"}\n' "https://<your hub>" "$KEY" "$WEBHOOK_SECRET" > ~/.config/gh-live/config.json
```

Check it: `curl https://<your hub>/` shows `"STREAM_KEY":true` and `"GITHUB_WEBHOOK_SECRET":true`.

**First Worker on this account?** Open https://dash.cloudflare.com → Workers & Pages once and pick your
`workers.dev` subdomain. Deploys fail until you do.

## 2. A custom domain (optional)

The domain's DNS has to be on Cloudflare in the same account. Add it at dash.cloudflare.com (Add a site)
first. Then add this to `wrangler.toml` and deploy again:

```toml
routes = [{ pattern = "hooks.example.com", custom_domain = true }]
```

Cloudflare creates the DNS record and the certificate. Both can take a few minutes; `curl https://hooks.example.com/`
answers once they're done. API tokens also need Zone → DNS → Edit on that zone.

## 3. Hook repos

**One repo:** Settings → Webhooks → Add webhook.
- Payload URL: `https://<your hub>/github`
- Content type: `application/json`
- Secret: your `GITHUB_WEBHOOK_SECRET`
- Events: "Let me select individual events", then tick Pull requests, Issues, Issue comments,
  Pull request reviews, Pull request review comments, Check suites, Workflow runs and Pushes.

Or with the GitHub CLI:

```sh
jq -n --arg url "https://<your hub>/github" --arg s "$WEBHOOK_SECRET" '{name:"web",active:true,
  events:["pull_request","issues","issue_comment","pull_request_review","pull_request_review_comment","check_suite","workflow_run","push"],
  config:{url:$url,content_type:"json",secret:$s}}' | gh api repos/OWNER/NAME/hooks --input -
```

**A whole org:** the same, under the org's Settings → Webhooks, or `gh api orgs/ORG/hooks`. It needs an org
owner and `gh auth refresh -s admin:org_hook`. New repos in the org are covered automatically.

**A GitHub App:** the way to cover a whole account (personal accounts have no account-wide webhook) or to
pick repos in GitHub's UI. `bunx gh-live setup https://github.com/OWNER` does all of this; by hand it's:
1. With the webhook secret as the bearer token, `POST https://<your hub>/admin/apps` with `{"owner":"OWNER","type":"user"}`
   (or `"org"`). It answers `{"url": …}`.
2. Open that URL. It posts a prefilled app to GitHub: webhook `https://<your hub>/github`, read access to Pull
   requests, Issues, Checks, Actions and Contents, and the events above. Click **Create GitHub App**.
3. GitHub sends you back to the hub, which takes the app's private key, sets the app's webhook secret to the hub's own,
   and forwards you to the install page. Pick the repos and click **Install**.

The key stays in the hub's Durable Object storage. The hub uses it to retry failed deliveries every 5 minutes
(`POST /admin/redeliver` runs it at once) and to show the app's installations and deliveries (`GET /admin/apps`).
After rotating `GITHUB_WEBHOOK_SECRET`, `POST /admin/apps/sync` re-points every app (`gh-live setup --deploy` does it for you).

An app you made yourself also works: give it the hub's webhook URL and secret. The hub checks the signature
the same way, but it won't retry that app's failed deliveries, because it doesn't have the app's key.

GitHub sends a `ping` when a hook is created. You can watch for it with:

```sh
gh-live tail --kind ping --text
```

If it doesn't arrive, open the hook's Recent Deliveries in GitHub:
- 401: the secret differs from the hub's.
- 404: wrong URL; it must end in `/github`.
- 500: the hub has no `GITHUB_WEBHOOK_SECRET`.
- Connection errors: DNS or the certificate isn't ready yet.

## 4. Connect clients

On each machine:

```sh
bunx gh-live setup --connect https://<your hub>          # asks for the key and writes ~/.config/gh-live/config.json
# or
export GH_LIVE_URL=https://<your hub> GH_LIVE_KEY=…
gh-live status
```

## Rotating keys

- **Stream key:** `wrangler secret put STREAM_KEY` with a new value, then update every client's config.
- **Webhook secret:** `wrangler secret put GITHUB_WEBHOOK_SECRET`, then update each hook's secret
  (`bunx gh-live setup --repo OWNER/NAME` does that, after you put the new value in the config file's `webhookSecret`),
  and the hub's apps (`POST /admin/apps/sync`, or `bunx gh-live setup --deploy`).

## Removing it

```sh
gh api -X DELETE repos/OWNER/NAME/hooks/HOOK_ID     # for each hook (setup records the ids in the config)
npx wrangler delete --name <worker name>
rm -r ~/.config/gh-live
```
