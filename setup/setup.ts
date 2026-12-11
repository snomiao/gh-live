// `gh-live setup`: deploy a hub to your Cloudflare account (or connect to one), hook GitHub repos/orgs
// to it, and check each step until events actually arrive. Every prompt has a flag, so it also runs
// without a TTY (CI, agents, headless servers).
import * as p from "@clack/prompts";
import { copyFileSync, mkdirSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";
import {
  baseUrl, configPath, envVar, deliveryHint, deployHint, exists, gh, GITHUB_EVENTS, has, health, hookUrl, hubAdmin, isHostname, isWorkerName,
  lastDelivery, mcpCall, mcpUrl, newSecret, openUrl, ownerType, parseAccounts, parseDeployUrl, parseResource, parseTarget, pingHook, readConfig, run, sleep,
  upsertHook, wranglerCommand, wranglerToml, writeConfig, type App, type Config, type Hook,
} from "./lib.ts";

const HELP = `gh-live setup: deploy a hub on Cloudflare, send GitHub events to it, and check that they arrive.

  bunx gh-live setup                                interactive
  bunx gh-live setup <url>…                         paste what you have; setup works out what each one is:
    https://github.com/me    https://github.com/orgs/my-org    a GitHub App for every repo there (the hub keeps its key)
    https://github.com/me/app                       a webhook on one repo
    https://github.com/apps/<slug>                  change which repos an app of this hub covers
    https://dash.cloudflare.com/<account>[/workers/services/view/<name>]   deploy into that account (and Worker)
    https://hooks.example.com                       connect to that hub, or deploy one there if there's none
  bunx gh-live setup --deploy --name gh-live --domain hooks.example.com --github-app me
  bunx gh-live setup --connect https://hooks.example.com --key …     use a hub someone else deployed
  bunx gh-live setup --repo me/other                hook more repos (owner/name) or orgs (a bare name) with webhooks
  bunx gh-live setup --doctor                       check the hub, every hook and every app

Flags: --deploy, --name <worker>, --domain <hostname> | --workers-dev, --public | --no-public, --cloudflare <account url|id>,
       --connect <url>, --key <stream key>, --repo <owner/name|org>, --github-app <owner> (both repeatable), --doctor
Env:   CLOUDFLARE_API_TOKEN (+ CLOUDFLARE_ACCOUNT_ID) to deploy without a browser;
       GH_LIVE_KEY / GH_LIVE_WEBHOOK_SECRET to reuse existing secrets; GH_LIVE_CONFIG for another config file
       (the old GHWH_* names work too); GH_LIVE_BROWSER: the command that opens GitHub pages ("none": print them).
Config: ${configPath()}`;

class Quit extends Error {}

type Opts = {
  deploy: boolean; doctor: boolean; connect?: string; key?: string; name?: string; domain?: string; workersDev: boolean;
  public?: boolean; accountId?: string; repos: string[]; apps: string[]; appSlugs: string[]; hosts: string[];
};

const interactive = () => !!(process.stdin.isTTY && process.stdout.isTTY);

/** clack's spinner on a terminal; plain step lines in logs (CI, agents), where frames would pile up. */
function spinner(): { start(m: string): void; message(m: string): void; stop(m: string): void } {
  if (interactive()) return p.spinner();
  return { start: m => p.log.step(m), message: () => {}, stop: m => p.log.info(m) };
}

/** A prompt, or — without a TTY — the flag that should have answered it. */
async function ask<T>(prompt: () => Promise<T | symbol>, flag: string): Promise<T> {
  if (!interactive()) throw new Quit(`no TTY to ask on; pass ${flag}`);
  const v = await prompt();
  if (p.isCancel(v)) throw new Quit("cancelled");
  return v as T;
}

export async function main(argv: string[]): Promise<number> {
  let opts: Opts;
  try {
    const { values, positionals } = parseArgs({
      args: argv,
      allowPositionals: true,
      options: {
        deploy: { type: "boolean" }, doctor: { type: "boolean" }, connect: { type: "string" }, key: { type: "string" },
        name: { type: "string" }, domain: { type: "string" }, "workers-dev": { type: "boolean" },
        public: { type: "boolean" }, "no-public": { type: "boolean" }, repo: { type: "string", multiple: true }, help: { type: "boolean", short: "h" },
        "github-app": { type: "string", multiple: true }, cloudflare: { type: "string" },
      },
    });
    if (values.help) { console.log(HELP); return 0; }
    opts = {
      deploy: !!values.deploy, doctor: !!values.doctor, connect: values.connect, key: values.key, name: values.name, domain: values.domain,
      workersDev: !!values["workers-dev"], public: values["no-public"] ? false : values.public, repos: values.repo ?? [],
      apps: values["github-app"] ?? [], appSlugs: [], hosts: [],
    };
    const cf = values.cloudflare ? (/^[0-9a-f]{32}$/.test(values.cloudflare) ? { type: "cloudflare" as const, accountId: values.cloudflare } : parseResource(values.cloudflare)) : null;
    if (cf && cf.type !== "cloudflare") throw new Error("--cloudflare takes a dash.cloudflare.com URL or a 32-character account id");
    for (const r of [...(cf ? [cf] : []), ...positionals.map(x => parseResource(x) ?? x)]) {
      if (typeof r === "string") throw new Error(`don't know what "${r}" is: paste a GitHub, Cloudflare dashboard or hub URL`);
      if (r.type === "owner") opts.apps.push(r.owner);
      else if (r.type === "repo") opts.repos.push(r.target);
      else if (r.type === "app") opts.appSlugs.push(r.slug);
      else if (r.type === "host") opts.hosts.push(r.url);
      else { opts.accountId = r.accountId; opts.name ??= r.worker; opts.deploy = true; }
    }
  } catch (e: any) {
    console.error(`gh-live setup: ${e.message}\n\n${HELP}`);
    return 1;
  }

  p.intro("gh-live setup");
  try {
    let cfg = readConfig();
    if (cfg) p.log.info(`Using ${configPath()} (hub ${cfg.url})`);
    for (const url of opts.hosts) { // a pasted hub URL: this hub, another hub to connect to, or a hostname to deploy on
      if (cfg?.url === url) continue;
      const h = await health(url, 5_000);
      if (typeof h !== "string") opts.connect ??= url;
      else { opts.domain ??= new URL(url).hostname; opts.deploy = true; }
    }
    const sources = opts.repos.length + opts.apps.length + opts.appSlugs.length;
    let action: "deploy" | "connect" | "hook" | "doctor";
    if (opts.doctor) action = "doctor";
    else if (opts.connect) action = "connect";
    else if (opts.deploy || opts.name || opts.domain) action = "deploy";
    else if (sources && cfg) action = "hook";
    else {
      action = await ask(() => p.select({
        message: "What do you want to do?",
        options: cfg
          ? [
            { value: "hook", label: "Send events from more repos, accounts or orgs" },
            { value: "deploy", label: "Redeploy or change my hub", hint: "keeps its keys" },
            { value: "doctor", label: "Check the hub and every hook" },
            { value: "connect", label: "Use a different, existing hub" },
          ]
          : [
            { value: "deploy", label: "Deploy a new hub on my Cloudflare account", hint: "free plan is enough" },
            { value: "connect", label: "Connect to an existing hub", hint: "someone already deployed one" },
          ],
      }), "--deploy, --connect, --repo or --doctor");
    }
    if (action === "deploy") cfg = await deploy(cfg, opts);
    if (action === "connect") cfg = await connect(opts);
    if (action === "doctor") { if (!cfg) throw new Quit("no hub configured yet"); await doctor(cfg); p.outro("Done."); return 0; }
    if (!cfg) throw new Quit("no hub configured");
    if (action === "hook" || action === "deploy" || (action === "connect" && cfg.webhookSecret)) {
      await askSources(opts);
      cfg = await hookFlow(cfg, opts);
      cfg = await appFlow(cfg, opts);
    }
    finish(cfg);
    return unfinished ? 1 : 0;
  } catch (e: any) {
    if (e instanceof Quit) { p.cancel(e.message); return 1; }
    p.log.error(String(e?.stack ?? e));
    p.cancel("setup failed");
    return 1;
  }
}

// ---- deploy ---------------------------------------------------------------------------------

async function deploy(prev: Config | null, opts: Opts): Promise<Config> {
  const wr = await wranglerCommand();
  if (!wr) throw new Quit("deploying needs wrangler, which needs Node.js 22+ or Bun. Install one of them and run setup again.");
  const s = spinner();

  // 1. Cloudflare login.
  let accountId = opts.accountId ?? process.env.CLOUDFLARE_ACCOUNT_ID ?? prev?.worker?.accountId;
  for (;;) {
    s.start("Checking your Cloudflare login (first run downloads wrangler)");
    const who = await run(wr[0], [...wr.slice(1), "whoami"]);
    const accounts = parseAccounts(who.out);
    if (who.code === 0 && (accounts.length || /logged in/i.test(who.out))) {
      s.stop(`Logged in to Cloudflare${accounts.length === 1 ? ` (${accounts[0].name})` : ""}`);
      if (!accountId && accounts.length === 1) accountId = accounts[0].id;
      if (!accountId && accounts.length > 1) {
        accountId = await ask(() => p.select({ message: "Which Cloudflare account?", options: accounts.map(a => ({ value: a.id, label: a.name, hint: a.id })) }), "CLOUDFLARE_ACCOUNT_ID");
      }
      break;
    }
    s.stop("Not logged in to Cloudflare");
    if (process.env.CLOUDFLARE_API_TOKEN) throw new Quit(`Cloudflare rejected CLOUDFLARE_API_TOKEN:\n${tail(who.out)}`);
    const how = await ask(() => p.select({
      message: "How do you want to log in to Cloudflare?",
      options: [
        { value: "browser", label: "Browser login (wrangler login)", hint: "needs a browser on this machine, or an SSH tunnel" },
        { value: "token", label: "Paste an API token", hint: "best on servers without a browser" },
      ],
    }), "CLOUDFLARE_API_TOKEN (and CLOUDFLARE_ACCOUNT_ID)");
    if (how === "browser") {
      p.note(
        "wrangler opens a Cloudflare page; after you allow it, the browser calls back to localhost:8976 on THIS machine.\n" +
        "On a remote server, first connect with:  ssh -L 8976:localhost:8976 <server>\nthen open the printed URL in your local browser.",
        "Browser login",
      );
      await run(wr[0], [...wr.slice(1), "login"], { inherit: true });
    } else {
      p.note(
        "1. Open https://dash.cloudflare.com/profile/api-tokens → Create Token\n" +
        "2. Use the \"Edit Cloudflare Workers\" template (for a custom domain, also allow Zone → DNS → Edit on that zone)\n" +
        "3. Create it and paste it below. It's used for this run only, never written to disk.",
        "API token",
      );
      process.env.CLOUDFLARE_API_TOKEN = await ask(() => p.password({ message: "Cloudflare API token", validate: v => (v?.trim() ? undefined : "required") }), "CLOUDFLARE_API_TOKEN");
    }
  }

  // 2. What to deploy.
  const name = opts.name ?? (interactive()
    ? await ask(() => p.text({ message: "Worker name", initialValue: prev?.worker?.name ?? "gh-live", validate: v => (isWorkerName(v ?? "") ? undefined : "lowercase letters, digits and dashes") }), "--name")
    : prev?.worker?.name ?? "gh-live");
  if (!isWorkerName(name)) throw new Quit(`bad worker name: ${name}`);
  let domain = opts.workersDev ? undefined : opts.domain;
  if (!opts.workersDev && domain === undefined) {
    domain = interactive()
      ? (await ask(() => p.select({
        message: "Where should the hub live?",
        initialValue: prev?.worker?.domain ? "custom" : "dev",
        options: [
          { value: "dev", label: "<name>.<your-subdomain>.workers.dev", hint: "nothing else to set up" },
          { value: "custom", label: "A custom domain, e.g. hooks.example.com", hint: "the domain must be on this Cloudflare account" },
        ],
      }), "--domain or --workers-dev")) === "custom"
        ? (await ask(() => p.text({ message: "Hostname", initialValue: prev?.worker?.domain ?? "", placeholder: "hooks.example.com", validate: v => (isHostname(v ?? "") ? undefined : "a hostname like hooks.example.com") }), "--domain")).trim()
        : undefined
      : prev?.worker?.domain;
  }
  if (domain !== undefined && !isHostname(domain)) throw new Quit(`bad hostname: ${domain}`);
  const publicEvents = opts.public ?? (interactive()
    ? await ask(() => p.confirm({
      message: "Serve public repos' events without a key? (Anyone with the URL could read them; private repos always need the key.)",
      initialValue: prev?.worker?.publicEvents ?? false,
    }), "--public or --no-public")
    : prev?.worker?.publicEvents ?? false);

  const worker = { name, domain, accountId, publicEvents };
  const key = prev?.key ?? envVar("KEY") ?? newSecret();
  const webhookSecret = prev?.webhookSecret ?? envVar("WEBHOOK_SECRET") ?? newSecret();

  // 3. Deploy from ~/.config/gh-live/deploy/<name>.
  const dir = join(dirname(configPath()), "deploy", name);
  mkdirSync(join(dir, "src"), { recursive: true });
  const src = workerSource();
  for (const f of readdirSync(src)) if (f.endsWith(".ts") && !f.endsWith(".test.ts")) copyFileSync(join(src, f), join(dir, "src", f));
  writeFileSync(join(dir, "wrangler.toml"), wranglerToml(worker));
  let deployed: string;
  for (;;) {
    s.start(`Deploying the Worker "${name}"${domain ? ` on ${domain}` : ""}`);
    const r = await run(wr[0], [...wr.slice(1), "deploy"], { cwd: dir });
    if (r.code === 0) { s.stop("Deployed"); deployed = r.out; break; }
    s.stop("Deploy failed");
    p.log.error(tail(r.out));
    const hint = deployHint(r.out);
    if (hint) p.log.warn(hint);
    if (!(await ask(() => p.confirm({ message: "Try again?" }), "(fix the error above and re-run)"))) throw new Quit("not deployed");
  }

  // 4. Secrets (never on the command line: through a 0600 file that's removed right after).
  s.start("Setting the hub's secrets");
  const secretsFile = join(dir, ".secrets.json");
  writeFileSync(secretsFile, JSON.stringify({ GITHUB_WEBHOOK_SECRET: webhookSecret, STREAM_KEY: key }), { mode: 0o600 });
  const sec = await run(wr[0], [...wr.slice(1), "secret", "bulk", ".secrets.json"], { cwd: dir });
  rmSync(secretsFile, { force: true });
  if (sec.code !== 0) { s.stop("Setting secrets failed"); throw new Quit(tail(sec.out)); }
  s.stop("Secrets set");

  // 5. Wait until the hub answers with both secrets in place.
  let url = domain ? `https://${domain}` : parseDeployUrl(deployed);
  if (!url) url = baseUrl(await ask(() => p.text({ message: "Couldn't read the Worker's URL from wrangler. What is it?", placeholder: "https://gh-live.example.workers.dev" }), "--domain"));
  await waitHealthy(url, !!domain);

  const same = prev?.url === url;
  const cfg: Config = { url, key, webhookSecret, worker, hooks: same ? prev.hooks ?? [] : [], apps: same ? prev.apps ?? [] : [] };
  writeConfig(cfg);
  p.log.success(`Hub is up at ${url} (config saved to ${configPath()})`);
  // The hub's apps sign with its webhook secret; re-point them, in case the secret or the URL changed.
  try {
    const { results } = await hubAdmin(url, webhookSecret, "POST", "/admin/apps/sync");
    for (const r of results as { app: string; error: string | null }[]) (r.error ? p.log.warn : p.log.info)(`GitHub App ${r.app}: ${r.error ?? "webhook points at this hub"}`);
  } catch (e: any) { p.log.warn(`Couldn't update the hub's GitHub Apps: ${e.message}`); }
  return cfg;
}

async function waitHealthy(url: string, customDomain: boolean): Promise<void> {
  const s = spinner();
  s.start(`Waiting for ${url} to answer`);
  const until = Date.now() + (customDomain ? 10 : 3) * 60_000; // a new custom domain needs DNS and a certificate
  let last = "";
  for (;;) {
    const h = await health(url);
    if (typeof h !== "string" && h.secrets.GITHUB_WEBHOOK_SECRET && h.secrets.STREAM_KEY) { s.stop(`${url} answers (gh-live ${h.ghwh})`); return; }
    last = typeof h === "string" ? h : "secrets not visible yet";
    if (Date.now() > until) {
      s.stop(`${url} doesn't answer yet: ${last}`);
      if (await ask(() => p.confirm({ message: "Keep waiting?" }), "(re-run with --doctor later)")) return waitHealthy(url, customDomain);
      throw new Quit("the hub never answered");
    }
    s.message(`Waiting for ${url} to answer (${last})`);
    await sleep(5_000);
  }
}

/** The Worker's TypeScript: next to the bundled setup in the npm package, or in the repo. */
function workerSource(): string {
  const here = dirname(fileURLToPath(import.meta.url));
  const found = [envVar("WORKER_SRC"), join(here, "..", "worker", "src"), join(here, "worker", "src")]
    .find(d => d && exists(join(d, "index.ts")));
  if (!found) throw new Quit("can't find the Worker source (set GH_LIVE_WORKER_SRC)");
  return found;
}

// ---- connect --------------------------------------------------------------------------------

async function connect(opts: Opts): Promise<Config> {
  let url = opts.connect ? baseUrl(opts.connect) : "";
  for (;;) {
    if (!url) url = baseUrl(await ask(() => p.text({ message: "Hub URL", placeholder: "https://hooks.example.com" }), "--connect"));
    const h = await health(url);
    if (typeof h !== "string") break;
    p.log.error(`${url}: ${h}`);
    if (!interactive()) throw new Quit("not a gh-live hub");
    url = "";
  }
  let key = opts.key ?? envVar("KEY");
  for (;;) {
    if (key === undefined) key = (await ask(() => p.password({ message: "Stream key (leave empty for public repos only)" }), "--key")).trim() || undefined;
    try {
      const r = await mcpCall(url, key, "list_events", { limit: 1 });
      p.log.success(`Connected: ${key ? "full access" : "public repos only"}, last event #${r.last}`);
      break;
    } catch (e: any) {
      p.log.error(`The hub refused: ${e.message}${key ? "" : " (it doesn't serve public events without a key)"}`);
      if (!interactive()) throw new Quit("not connected");
      key = undefined;
    }
  }
  const webhookSecret = interactive()
    ? (await ask(() => p.password({ message: "Webhook secret, to hook repos from this machine (leave empty to skip)" }), "")).trim() || undefined
    : envVar("WEBHOOK_SECRET");
  const cfg: Config = { url, key, webhookSecret, hooks: [] };
  writeConfig(cfg);
  p.log.success(`Saved ${configPath()}`);
  return cfg;
}

// ---- hooks ----------------------------------------------------------------------------------

async function hookFlow(cfg: Config, opts: Opts): Promise<Config> {
  if (!cfg.webhookSecret) {
    p.log.warn("No webhook secret in the config, so this machine can't hook repos. Run setup where the hub was deployed, or --connect again with the secret.");
    return cfg;
  }
  const targets = opts.repos;
  if (!targets.length) return cfg;

  if (!(await has("gh")) || (await run("gh", ["auth", "status"])).code !== 0) {
    manualHook(cfg, targets);
    return cfg;
  }
  const hooks = [...(cfg.hooks ?? [])];
  for (const raw of targets) {
    const t = parseTarget(raw);
    if (!t) { p.log.error(`skipping "${raw}": use owner/name or an org name`); continue; }
    const hook = await hookOne(cfg, t);
    if (hook) {
      const i = hooks.findIndex(h => h.target === hook.target && h.type === hook.type);
      if (i >= 0) hooks[i] = hook; else hooks.push(hook);
      cfg = { ...cfg, hooks };
      writeConfig(cfg);
    }
  }
  return cfg;
}

/** Interactive, when nothing was named: what should send events to the hub. */
async function askSources(opts: Opts): Promise<void> {
  if (opts.repos.length || opts.apps.length || opts.appSlugs.length || !interactive()) return;
  const answer = await ask(() => p.text({
    message: "What should send events? Paste GitHub URLs, space separated (empty to skip):\n" +
      "  an account or org (github.com/me) gets a GitHub App: you pick its repos on GitHub, new ones included\n" +
      "  a repo (github.com/me/app) gets a webhook",
    placeholder: "https://github.com/me https://github.com/me/app",
    validate: v => (v ?? "").split(/[\s,]+/).filter(Boolean).every(t => ["owner", "repo", "app"].includes(parseResource(t)?.type ?? "")) ? undefined : "use github.com/<account>, github.com/<owner>/<repo> or github.com/apps/<slug>",
  }), "--github-app or --repo");
  for (const t of answer.split(/[\s,]+/).filter(Boolean)) {
    const r = parseResource(t)!;
    if (r.type === "owner") opts.apps.push(r.owner); else if (r.type === "repo") opts.repos.push(r.target); else if (r.type === "app") opts.appSlugs.push(r.slug);
  }
}

// ---- GitHub Apps ----------------------------------------------------------------------------

type HubApp = App & { ownerType: "user" | "org"; url: string; installations: { id: number; account: string; selection: string; suspended: boolean; settings: string }[];
  lastDelivery: { event: string; action?: string; code: number; at: string } | null; failing: number;
  gaveUp?: { event: string; action: string | null; code: number; at: string }[]; error?: string };

/** An app per owner, created and held by the hub: open GitHub's pages, then wait for the install to reach the hub. */
async function appFlow(cfg: Config, opts: Opts): Promise<Config> {
  if (!opts.apps.length && !opts.appSlugs.length) return cfg;
  if (!cfg.webhookSecret) {
    p.log.warn("Managing GitHub Apps needs the hub's webhook secret, which this machine doesn't have. Run setup where the hub was deployed, or --connect again with the secret.");
    return cfg;
  }
  const known = async () => ((await hubAdmin(cfg.url, cfg.webhookSecret!, "GET", "/admin/apps")).apps as HubApp[]);
  let apps: HubApp[];
  try { apps = await known(); } catch (e: any) { p.log.error(e.message); return cfg; }

  for (const slug of opts.appSlugs) {
    const app = apps.find(a => a.slug.toLowerCase() === slug.toLowerCase());
    if (!app) { p.log.error(`${slug} isn't one of this hub's apps (it has: ${apps.map(a => a.slug).join(", ") || "none"}). Name its owner instead: gh-live setup https://github.com/<owner>`); continue; }
    await install(cfg, app.owner, app.installations[0]?.settings ?? `${app.url}/installations/new`);
  }

  for (const owner of opts.apps) {
    const app = apps.find(a => a.owner.toLowerCase() === owner.toLowerCase());
    if (app) {
      const inst = app.installations.find(i => i.account?.toLowerCase() === owner.toLowerCase());
      if (inst) {
        p.log.success(`${owner}: the app ${app.slug} is installed on ${inst.selection === "all" ? "all repositories" : "selected repositories"}. Change that at ${inst.settings}`);
        continue;
      }
      await install(cfg, owner, `${app.url}/installations/new`);
      continue;
    }
    const type = await ownerType(owner);
    if (!type) { p.log.error(`${owner}: no such GitHub account or org`); continue; }
    let start: { url: string };
    try { start = await hubAdmin(cfg.url, cfg.webhookSecret, "POST", "/admin/apps", { owner, type }); } catch (e: any) { p.log.error(`${owner}: ${e.message}`); continue; }
    p.note(
      [
        `1. GitHub shows a filled-in form for the app gh-live-${owner}${type === "org" ? " (you need to own the org)" : ""}. Click "Create GitHub App".`,
        `   (If the name is taken, change it there; nothing else needs editing.)`,
        `2. Pick the repos to install it on: "All repositories" covers new ones too.`,
        `If GitHub asks you to confirm access first and then shows an EMPTY form, open the link below again:`,
        `it stays valid for an hour, and GitHub won't ask twice.`,
        ``,
        `The hub keeps the app's private key; it never comes to this machine.`,
        `If no browser opened: ${start.url}`,
      ].join("\n"),
      `GitHub App for ${owner}`,
    );
    await install(cfg, owner, start.url);
  }
  try {
    const list = await known();
    cfg = { ...cfg, apps: list.map(a => ({ owner: a.owner, id: a.id, slug: a.slug })) };
    writeConfig(cfg);
  } catch { /* the hub answered a moment ago; keep the config as is */ }
  return cfg;
}

/** Set when an app flow didn't finish, so setup exits 1. */
let unfinished = false;

/** Open the page, then wait (as long as the hub's link lasts: an hour) for that owner's install event to reach the hub. */
async function install(cfg: Config, owner: string, page: string): Promise<boolean> {
  const s = spinner();
  let since: number;
  try { since = (await mcpCall(cfg.url, cfg.key, "list_events", { limit: 1 })).last; } catch (e: any) { p.log.error(`couldn't ask the hub: ${e.message}`); return false; }
  if (!(await openUrl(page))) p.log.info(`Open this page: ${page}`);
  s.start(`Waiting for ${owner}'s install to reach the hub (finish on GitHub)`);
  const until = Date.now() + 60 * 60_000;
  while (Date.now() < until) {
    try {
      const got = await mcpCall(cfg.url, cfg.key, "wait_events", { since, kinds: ["install"], repos: [`${owner}/*`], timeout_s: 55 });
      // MCP rows are the event's fields plus seq.
      const ev = got.events.find(e => ["created", "added", "removed", "new_permissions_accepted", "unsuspend"].includes(e.action));
      if (ev) {
        s.stop(`${owner}: installed on ${ev.selection === "all" ? "all repositories" : `${ev.count} selected repositor${ev.count === 1 ? "y" : "ies"}`}; events reach the hub`);
        return true;
      }
      since = got.next_since;
    } catch (e: any) {
      s.message(`Waiting for ${owner}'s install (${e.message})`);
      await sleep(5_000);
    }
  }
  s.stop(`${owner}: no install seen within the hour`);
  p.log.warn(`The link has expired. Run this again for a new one: gh-live setup https://github.com/${owner}`);
  unfinished = true;
  return false;
}

/** Create/update one hook, ping it, and wait for the ping on the hub; offer fixes until it works. */
async function hookOne(cfg: Config, t: { target: string; type: "repo" | "org" }): Promise<Hook | null> {
  const s = spinner();
  for (;;) {
    s.start(`Hooking ${t.type} ${t.target}`);
    const res = await upsertHook(t, hookUrl(cfg.url), cfg.webhookSecret!);
    if ("error" in res) {
      s.stop(`Couldn't hook ${t.target}`);
      p.log.error(res.error);
      if (await retry()) continue;
      return null;
    }
    const hook: Hook = { ...t, id: res.id };
    s.message(`Pinging ${t.target} and waiting for the ping to reach the hub`);
    const ok = await pingArrives(cfg, hook);
    if (ok === true) { s.stop(`${t.target}: events reach the hub`); return hook; }
    s.stop(`${t.target}: the ping didn't arrive`);
    const d = await lastDelivery(hook);
    p.log.warn(d ? `Last delivery: ${deliveryHint(d)}` : typeof ok === "string" ? ok : "GitHub shows no delivery yet");
    if (await retry()) continue; // retrying also re-sends the URL, events and secret
    return hook;
  }
}

async function retry(): Promise<boolean> {
  if (!interactive()) return false;
  return (await ask(() => p.select({ message: "Retry?", options: [{ value: true, label: "Retry" }, { value: false, label: "Skip this one" }] }), "")) as boolean;
}

/** true when the ping shows up on the hub within 30s; a message when the hub can't be asked. */
async function pingArrives(cfg: Config, hook: Hook): Promise<true | false | string> {
  try {
    const since = (await mcpCall(cfg.url, cfg.key, "list_events", { limit: 1 })).last;
    const ping = await pingHook(hook);
    if (!ping.ok) return `GitHub refused the ping: ${ping.out.trim().split("\n").slice(-1)[0]}`;
    const got = await mcpCall(cfg.url, cfg.key, "wait_events", {
      since, kinds: ["ping"], repos: [hook.type === "org" ? `${hook.target}/*` : hook.target], timeout_s: 30,
    });
    return got.events.some(e => e.hookId === hook.id || !e.hookId) ? true : false;
  } catch (e: any) {
    return `couldn't ask the hub: ${e.message}`;
  }
}

function manualHook(cfg: Config, targets: string[]): void {
  p.note(
    [
      "GitHub CLI (gh) isn't installed or logged in, so add the webhooks by hand",
      "(or install gh, run `gh auth login`, and run setup again):",
      "",
      "  Repo: Settings → Webhooks → Add webhook    Org: Settings → Webhooks → Add webhook",
      `  Payload URL:   ${hookUrl(cfg.url)}`,
      "  Content type:  application/json",
      `  Secret:        the webhookSecret in ${configPath()}`,
      `  Events:        ${GITHUB_EVENTS.join(", ")}`,
      "",
      `For: ${targets.join(", ")}. GitHub sends a ping when you save; \`bunx gh-live setup --doctor\` or \`gh-live tail --kind ping\` shows it arriving.`,
    ].join("\n"),
    "Add the webhook",
  );
}

// ---- doctor / finish ------------------------------------------------------------------------

async function doctor(cfg: Config): Promise<void> {
  const h = await health(cfg.url);
  if (typeof h === "string") p.log.error(`${cfg.url}: ${h}`);
  else {
    const missing = Object.entries(h.secrets).filter(([, v]) => !v).map(([k]) => k);
    (missing.length ? p.log.warn : p.log.success)(`${cfg.url}: gh-live ${h.ghwh}${missing.length ? `, missing secrets: ${missing.join(", ")}` : ""}, public events ${h.publicEvents ? "on" : "off"}`);
  }
  try {
    const r = await mcpCall(cfg.url, cfg.key, "list_events", { limit: 1 });
    p.log.success(`Stream key ${cfg.key ? "accepted" : "not set (public only)"}; last event #${r.last}`);
  } catch (e: any) { p.log.error(`MCP: ${e.message}`); }
  if (cfg.webhookSecret) {
    try {
      const apps = (await hubAdmin(cfg.url, cfg.webhookSecret, "GET", "/admin/apps")).apps as HubApp[];
      for (const a of apps) {
        const where = a.installations.map(i => `${i.account} (${i.selection}${i.suspended ? ", suspended" : ""})`).join(", ");
        const last = a.lastDelivery ? `last delivery ${a.lastDelivery.event} → ${a.lastDelivery.code}` : "no deliveries yet";
        if (a.error) p.log.error(`App ${a.slug}: ${a.error}`);
        else if (!a.installations.length) p.log.warn(`App ${a.slug}: not installed anywhere. Install it: ${a.url}/installations/new`);
        else (a.failing ? p.log.warn : p.log.success)(`App ${a.slug}: installed on ${where}; ${last}${a.failing ? `; ${a.failing} failed recently (the hub retries them every 5 minutes)` : ""}`);
        for (const g of a.gaveUp ?? []) p.log.info(`  gave up on ${g.event}${g.action ? `/${g.action}` : ""} from ${g.at} (HTTP ${g.code}) after 3 retries`);
      }
    } catch (e: any) { p.log.warn(`GitHub Apps: ${e.message}`); }
  }
  if (!cfg.hooks?.length) { p.log.info("No webhooks recorded in the config."); return; }
  if (!(await has("gh"))) { p.log.warn("gh isn't installed: can't check the hooks."); return; }
  for (const hook of cfg.hooks) {
    const d = await lastDelivery(hook);
    if (!d) p.log.warn(`${hook.target}: no deliveries yet (or no access to the hook)`);
    else if (d.code >= 200 && d.code < 300) p.log.success(`${hook.target}: last delivery ${d.event} → ${d.code}`);
    else p.log.error(`${hook.target}: ${deliveryHint(d)}`);
  }
}

function finish(cfg: Config): void {
  const conf = configPath();
  p.note(
    [
      "gh-live status                                   check the connection",
      "gh-live tail --text                              watch events live",
      "gh-live wait --state ~/.gh-live/my-agent -t 600  block until the next event (agent loops)",
      "",
      "MCP (Claude Code; other clients take the same URL and header):",
      `  claude mcp add --transport http gh-live ${mcpUrl(cfg.url)} \\`,
      `    --header "Authorization: Bearer $(node -p "require('${conf}').key")"`,
      "",
      "Other machines: bunx gh-live setup --connect " + cfg.url,
      `(the stream key and webhook secret are in ${conf}; keep that file private)`,
    ].join("\n"),
    "Next",
  );
  p.outro(`Hub: ${cfg.url}`);
}

const tail = (s: string, n = 15) => s.trim().split("\n").slice(-n).join("\n");

// Run directly from source (`bun setup/setup.ts`); the npm launcher imports main() instead.
if (/setup\.ts$/.test(process.argv[1] ?? "")) process.exit(await main(process.argv.slice(2)));
