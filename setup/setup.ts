// `gh-live setup`: deploy a hub to your Cloudflare account (or connect to one), hook GitHub repos/orgs
// to it, and check each step until events actually arrive. Every prompt has a flag, so it also runs
// without a TTY (CI, agents, headless servers).
import * as p from "@clack/prompts";
import { copyFileSync, mkdirSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";
import {
  baseUrl, configPath, envVar, deliveryHint, deployHint, exists, gh, GITHUB_EVENTS, has, health, hookUrl, isHostname, isWorkerName,
  lastDelivery, mcpCall, mcpUrl, newSecret, parseAccounts, parseDeployUrl, parseTarget, pingHook, readConfig, run, sleep,
  upsertHook, wranglerCommand, wranglerToml, writeConfig, type Config, type Hook,
} from "./lib.ts";

const HELP = `gh-live setup: deploy a hub on Cloudflare, hook GitHub repos to it, and check that events arrive.

  bunx gh-live setup                         interactive
  bunx gh-live setup --deploy --name gh-live --domain hooks.example.com --repo me/app --repo my-org
  bunx gh-live setup --connect https://hooks.example.com --key …     use a hub someone else deployed
  bunx gh-live setup --repo me/other          hook more repos (owner/name) or orgs (a bare name)
  bunx gh-live setup --doctor                 check the hub and every hook

Flags: --deploy, --name <worker>, --domain <hostname> | --workers-dev, --public | --no-public,
       --connect <url>, --key <stream key>, --repo <owner/name|org> (repeatable), --doctor
Env:   CLOUDFLARE_API_TOKEN (+ CLOUDFLARE_ACCOUNT_ID) to deploy without a browser;
       GH_LIVE_KEY / GH_LIVE_WEBHOOK_SECRET to reuse existing secrets; GH_LIVE_CONFIG for another config file
       (the old GHWH_* names work too).
Config: ${configPath()}`;

class Quit extends Error {}

type Opts = {
  deploy: boolean; doctor: boolean; connect?: string; key?: string; name?: string; domain?: string; workersDev: boolean;
  public?: boolean; repos: string[];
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
    const { values } = parseArgs({
      args: argv,
      options: {
        deploy: { type: "boolean" }, doctor: { type: "boolean" }, connect: { type: "string" }, key: { type: "string" },
        name: { type: "string" }, domain: { type: "string" }, "workers-dev": { type: "boolean" },
        public: { type: "boolean" }, "no-public": { type: "boolean" }, repo: { type: "string", multiple: true }, help: { type: "boolean", short: "h" },
      },
    });
    if (values.help) { console.log(HELP); return 0; }
    opts = {
      deploy: !!values.deploy, doctor: !!values.doctor, connect: values.connect, key: values.key, name: values.name, domain: values.domain,
      workersDev: !!values["workers-dev"], public: values["no-public"] ? false : values.public, repos: values.repo ?? [],
    };
  } catch (e: any) {
    console.error(`gh-live setup: ${e.message}\n\n${HELP}`);
    return 1;
  }

  p.intro("gh-live setup");
  try {
    let cfg = readConfig();
    if (cfg) p.log.info(`Using ${configPath()} (hub ${cfg.url})`);
    let action: "deploy" | "connect" | "hook" | "doctor";
    if (opts.doctor) action = "doctor";
    else if (opts.connect) action = "connect";
    else if (opts.deploy || opts.name || opts.domain) action = "deploy";
    else if (opts.repos.length && cfg) action = "hook";
    else {
      action = await ask(() => p.select({
        message: "What do you want to do?",
        options: cfg
          ? [
            { value: "hook", label: "Hook more repos or orgs to my hub" },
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
    if (action === "hook" || action === "deploy" || (action === "connect" && cfg.webhookSecret)) cfg = await hookFlow(cfg, opts);
    finish(cfg);
    return 0;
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
  let accountId = process.env.CLOUDFLARE_ACCOUNT_ID ?? prev?.worker?.accountId;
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

  const cfg: Config = { url, key, webhookSecret, worker, hooks: prev?.url === url ? prev.hooks ?? [] : [] };
  writeConfig(cfg);
  p.log.success(`Hub is up at ${url} (config saved to ${configPath()})`);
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
  let targets = opts.repos;
  if (!targets.length) {
    if (!interactive()) return cfg;
    const answer = await ask(() => p.text({
      message: "Repos or orgs to hook (owner/name, or an org name; space or comma separated; empty to skip)",
      placeholder: "me/app my-org",
      validate: v => (v ?? "").split(/[\s,]+/).filter(Boolean).every(t => parseTarget(t)) ? undefined : "use owner/name for a repo, or a bare org name",
    }), "--repo");
    targets = answer.split(/[\s,]+/).filter(Boolean);
  }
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
  if (!cfg.hooks?.length) { p.log.info("No hooks recorded in the config."); return; }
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
