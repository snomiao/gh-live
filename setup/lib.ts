// Helpers for `gh-live setup`: config file, commands, wrangler, gh and the hub's own endpoints.
// Kept free of prompts so `bun test` covers them.
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";

/** The GitHub events a hook should send (see worker/src/events.ts). */
export const GITHUB_EVENTS = ["pull_request", "issues", "issue_comment", "pull_request_review", "pull_request_review_comment", "check_suite", "workflow_run", "push"];

export type Hook = { target: string; type: "repo" | "org"; id: number };
/** A GitHub App the hub created and holds the key of (the key never leaves the hub). */
export type App = { owner: string; id: number; slug: string };
export type Config = {
  url: string;                 // https://hooks.example.com (no trailing slash)
  key?: string;                // STREAM_KEY; absent = public events only
  webhookSecret?: string;      // GITHUB_WEBHOOK_SECRET; needed to hook repos
  worker?: { name: string; domain?: string; accountId?: string; publicEvents: boolean };
  hooks?: Hook[];
  apps?: App[];
};

// ---- config ---------------------------------------------------------------------------------

/** `GH_LIVE_<name>`, else the old `GHWH_<name>` (gh-live was called ghwh); empty counts as unset. */
export function envVar(name: string, env: Record<string, string | undefined> = process.env): string | undefined {
  return env[`GH_LIVE_${name}`]?.trim() || env[`GHWH_${name}`]?.trim() || undefined;
}

/** Same lookup as the Rust CLI: $GH_LIVE_CONFIG, else gh-live/config.json under $XDG_CONFIG_HOME or ~/.config,
 *  else the old ghwh/config.json there if only that one exists. */
export function configPath(env: Record<string, string | undefined> = process.env, exists = existsSync): string {
  const set = envVar("CONFIG", env);
  if (set) return set;
  const base = env.XDG_CONFIG_HOME?.startsWith("/") ? env.XDG_CONFIG_HOME : join(homedir(), ".config");
  const next = join(base, "gh-live", "config.json"), old = join(base, "ghwh", "config.json");
  return !exists(next) && exists(old) ? old : next;
}

export function readConfig(path = configPath()): Config | null {
  try { return JSON.parse(readFileSync(path, "utf8")); } catch { return null; }
}

/** Written 0600: it holds the stream key and the webhook secret. */
export function writeConfig(cfg: Config, path = configPath()): void {
  mkdirSync(dirname(path), { recursive: true, mode: 0o700 });
  const tmp = `${path}.tmp`;
  writeFileSync(tmp, JSON.stringify(cfg, null, 2) + "\n", { mode: 0o600 });
  chmodSync(tmp, 0o600);
  renameSync(tmp, path);
}

export const newSecret = () => randomBytes(32).toString("hex");

// ---- URLs -----------------------------------------------------------------------------------

/** "hooks.example.com", "https://hooks.example.com/mcp", "wss://…/github/stream" → "https://hooks.example.com" */
export function baseUrl(input: string): string {
  let u = input.trim().replace(/\/+$/, "");
  if (!/^[a-z]+:\/\//i.test(u)) u = (/^(localhost|127\.0\.0\.1)(:|$)/.test(u) ? "http://" : "https://") + u;
  u = u.replace(/^ws:/i, "http:").replace(/^wss:/i, "https:");
  return u.replace(/\/(github\/stream|github|mcp)$/, "");
}
export const hookUrl = (base: string) => `${base}/github`;

/** Whether two hook URLs point at the same endpoint: the host's case and trailing slashes don't count, so a
 *  hook made as `https://Hooks.example.com/github/` is updated, not duplicated (a duplicate delivers every
 *  event twice, under different delivery ids). */
export function sameHookUrl(a: unknown, b: unknown): boolean {
  if (typeof a !== "string" || typeof b !== "string") return false;
  const norm = (s: string) => {
    try {
      const u = new URL(s.trim());
      return `${u.protocol}//${u.host}${u.pathname.replace(/\/+$/, "")}${u.search}`;
    } catch { return s.trim().replace(/\/+$/, ""); }
  };
  return norm(a) === norm(b);
}
export const mcpUrl = (base: string) => `${base}/mcp`;

/** A hostname we could put a Worker custom domain on. */
export const isHostname = (h: string) => /^(?=.{1,253}$)([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$/i.test(h.trim());
export const isWorkerName = (n: string) => /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/.test(n);
/** owner/name → repo; a bare name → org. */
export function parseTarget(t: string): { target: string; type: "repo" | "org" } | null {
  const s = t.trim().replace(/^https:\/\/github\.com\//, "").replace(/\/+$/, "");
  if (/^[\w.-]+\/[\w.-]+$/.test(s)) return { target: s, type: "repo" };
  if (/^[\w-]+$/.test(s)) return { target: s, type: "org" };
  return null;
}

/** What a URL pasted into `gh-live setup <url>…` stands for. */
export type Resource =
  | { type: "owner"; owner: string }                      // github.com/<user|org>, github.com/orgs/<org>: a GitHub App for all of it
  | { type: "repo"; target: string }                      // github.com/<owner>/<name>[/…], or owner/name: a repo hook
  | { type: "app"; slug: string }                         // github.com/apps/<slug>, …/settings/apps/<slug>: an app the hub has
  | { type: "cloudflare"; accountId: string; worker?: string } // dash.cloudflare.com/<account>[/workers/services/view/<name>]
  | { type: "host"; url: string };                        // anything else: a hub to connect to, or a hostname to deploy on

const LOGIN = /^[A-Za-z0-9](?:[A-Za-z0-9-]{0,38})$/;
const RESERVED = new Set(["settings", "organizations", "apps", "marketplace", "explore", "topics", "notifications", "sponsors", "login", "new", "features", "pulls", "issues", "search", "codespaces", "enterprise", "about", "pricing"]);

export function parseResource(input: string): Resource | null {
  const s = input.trim();
  if (!/^[a-z]+:\/\//i.test(s)) {
    if (LOGIN.test(s)) return { type: "owner", owner: s };
    const m = /^([A-Za-z0-9-]+)\/([\w.-]+)$/.exec(s); // owner/name; a hostname's first part has a dot
    if (m && LOGIN.test(m[1])) return { type: "repo", target: `${m[1]}/${m[2].replace(/\.git$/, "")}` };
  }
  let u: URL;
  try { u = new URL(/^[a-z]+:\/\//i.test(s) ? s : `https://${s}`); } catch { return null; }
  const host = u.hostname.toLowerCase(), parts = u.pathname.split("/").filter(Boolean).map(decodeURIComponent);
  if (host === "github.com" || host === "www.github.com") {
    const [a, b, c, d, e] = parts;
    if (a === "apps" && b) return { type: "app", slug: b };
    if (a === "settings" && b === "apps" && c) return { type: "app", slug: c };
    if (a === "organizations" && c === "settings" && d === "apps" && e) return { type: "app", slug: e };
    if ((a === "orgs" || a === "organizations") && b && LOGIN.test(b)) return { type: "owner", owner: b };
    if (!a || RESERVED.has(a) || !LOGIN.test(a)) return null;
    return b ? { type: "repo", target: `${a}/${b.replace(/\.git$/, "")}` } : { type: "owner", owner: a };
  }
  if (host === "dash.cloudflare.com") {
    if (!/^[0-9a-f]{32}$/.test(parts[0] ?? "")) return null;
    const view = parts.indexOf("view");
    const worker = parts[1] === "workers" && view > 0 && parts[view + 1] ? parts[view + 1] : undefined;
    return { type: "cloudflare", accountId: parts[0], ...(worker ? { worker } : {}) };
  }
  if (isHostname(host) || /^(localhost|127\.0\.0\.1)$/.test(host)) return { type: "host", url: baseUrl(s) };
  return null;
}

// ---- commands -------------------------------------------------------------------------------

export type RunResult = { code: number; out: string };

/** Run a command, capturing stdout+stderr (or showing it, with `inherit`). Never throws for exit codes. */
export function run(cmd: string, args: string[], opts: { input?: string; env?: Record<string, string | undefined>; inherit?: boolean; cwd?: string } = {}): Promise<RunResult> {
  return new Promise(resolve => {
    let out = "";
    const child = spawn(cmd, args, {
      cwd: opts.cwd,
      env: { ...process.env, ...opts.env },
      stdio: opts.inherit ? "inherit" : ["pipe", "pipe", "pipe"],
      shell: process.platform === "win32",
    });
    child.on("error", e => resolve({ code: 127, out: String(e.message) }));
    if (!opts.inherit) {
      child.stdout!.on("data", d => (out += d));
      child.stderr!.on("data", d => (out += d));
      child.stdin!.end(opts.input ?? "");
    }
    child.on("close", code => resolve({ code: code ?? 1, out: stripAnsi(out) }));
  });
}

export const stripAnsi = (s: string) => s.replace(/\x1b\[[0-9;?]*[ -/]*[@-~]/g, "");
export const has = async (cmd: string) => (await run(cmd, ["--version"])).code === 0;

/** How to run wrangler here: it needs Node 22+, or Bun (run with --bun). */
export async function wranglerCommand(): Promise<string[] | null> {
  const node = await run("node", ["--version"]);
  const major = Number(/v(\d+)/.exec(node.out)?.[1] ?? 0);
  if (node.code === 0 && major >= 22) return (await has("npx")) ? ["npx", "-y", "wrangler@4"] : ["bunx", "wrangler@4"];
  if (await has("bun")) return ["bunx", "--bun", "wrangler@4"];
  return null;
}

/** Accounts listed by `wrangler whoami` (its table has "name │ 32-hex id" rows). */
export function parseAccounts(whoami: string): { name: string; id: string }[] {
  const seen = new Map<string, string>();
  for (const m of whoami.matchAll(/[│|]\s*([^│|\n]+?)\s*[│|]\s*([0-9a-f]{32})\s*[│|]/g)) seen.set(m[2], m[1]);
  return [...seen].map(([id, name]) => ({ id, name }));
}

/** The workers.dev URL `wrangler deploy` printed, if any. */
export const parseDeployUrl = (out: string) => /https:\/\/[a-z0-9.-]+\.workers\.dev/i.exec(out)?.[0] ?? null;

/** wrangler.toml for the deploy directory setup keeps under ~/.config/gh-live/deploy/<name>. */
export function wranglerToml(w: NonNullable<Config["worker"]>): string {
  return [
    `# Written by \`gh-live setup\`; re-run it to change this deployment.`,
    `name = ${JSON.stringify(w.name)}`,
    `main = "src/index.ts"`,
    `compatibility_date = "2026-09-01"`,
    ...(w.accountId ? [`account_id = ${JSON.stringify(w.accountId)}`] : []),
    `workers_dev = true`,
    `preview_urls = false`,
    ...(w.domain ? [`routes = [{ pattern = ${JSON.stringify(w.domain)}, custom_domain = true }]`] : []),
    ``,
    `[triggers]`,
    `crons = ["*/5 * * * *"]  # retries the GitHub Apps' failed deliveries`,
    ``,
    `[vars]`,
    `PUBLIC_EVENTS = "${w.publicEvents ? "true" : "false"}"`,
    ``,
    `[[durable_objects.bindings]]`,
    `name = "HUB"`,
    `class_name = "Hub"`,
    ``,
    `[[migrations]]`,
    `tag = "v1"`,
    `new_sqlite_classes = ["Hub"]`,
    ``,
  ].join("\n");
}

/** Hints for the usual `wrangler deploy` failures. */
export function deployHint(out: string): string | null {
  if (/workers\.dev subdomain|register a workers\.dev/i.test(out))
    return "This account has no workers.dev subdomain yet. Open https://dash.cloudflare.com → Workers & Pages once to pick one, then retry.";
  if (/more than one account|multiple accounts/i.test(out)) return "Several Cloudflare accounts: pick one (setup asks when it can read them from `wrangler whoami`).";
  if (/zone|custom domain|hostname/i.test(out) && /not found|could not find|does not exist|not.*(owned|in your account)/i.test(out))
    return "The custom domain's zone must be on this Cloudflare account (add the domain at dash.cloudflare.com first), or deploy without a custom domain.";
  if (/authentication|not logged in|10000|unauthorized/i.test(out)) return "Cloudflare refused the credentials. Log in again, or check the API token's permissions (Edit Cloudflare Workers).";
  return null;
}

// ---- gh -------------------------------------------------------------------------------------

export async function gh(args: string[], input?: unknown): Promise<{ ok: boolean; status: number; data: any; out: string }> {
  const r = await run("gh", ["api", ...args, ...(input === undefined ? [] : ["--input", "-"])], { input: input === undefined ? undefined : JSON.stringify(input) });
  let data: any = null;
  try { data = JSON.parse(r.out); } catch { /* not json */ }
  const status = Number(/HTTP (\d{3})/.exec(r.out)?.[1] ?? (r.code === 0 ? 200 : 0));
  return { ok: r.code === 0, status, data, out: r.out };
}

const hooksPath = (h: { target: string; type: "repo" | "org" }) => (h.type === "repo" ? `repos/${h.target}/hooks` : `orgs/${h.target}/hooks`);

/** Create the hook, or update the one already pointing at this hub. Returns its id or an error message. */
export async function upsertHook(t: { target: string; type: "repo" | "org" }, url: string, secret: string): Promise<{ id: number } | { error: string }> {
  const list = await gh([`${hooksPath(t)}?per_page=100`]);
  if (!list.ok) return { error: ghHint(list.out, t) };
  const existing = (Array.isArray(list.data) ? list.data : []).find((h: any) => sameHookUrl(h?.config?.url, url));
  const config = { url, content_type: "json", secret, insecure_ssl: "0" };
  const res = existing
    ? await gh(["-X", "PATCH", `${hooksPath(t)}/${existing.id}`], { active: true, events: GITHUB_EVENTS, config })
    : await gh(["-X", "POST", hooksPath(t)], { name: "web", active: true, events: GITHUB_EVENTS, config });
  if (!res.ok || !res.data?.id) return { error: ghHint(res.out, t) };
  return { id: res.data.id };
}

export const pingHook = (h: Hook) => gh(["-X", "POST", `${hooksPath(h)}/${h.id}/pings`]);

/** The newest delivery of a hook: what GitHub got back from the hub. */
export async function lastDelivery(h: Hook): Promise<{ status: string; code: number; event: string } | null> {
  const r = await gh([`${hooksPath(h)}/${h.id}/deliveries?per_page=1`]);
  const d = Array.isArray(r.data) ? r.data[0] : null;
  return d ? { status: String(d.status), code: Number(d.status_code), event: String(d.event) } : null;
}

export function ghHint(out: string, t: { target: string; type: "repo" | "org" }): string {
  const line = out.trim().split("\n").filter(Boolean).slice(-1)[0] ?? "gh failed";
  if (/HTTP 404|Not Found/i.test(out))
    return t.type === "org"
      ? `${line} — org hooks need an org owner and the admin:org_hook scope: gh auth refresh -h github.com -s admin:org_hook`
      : `${line} — the repo must exist and you need admin rights on it (gh auth status shows who you are)`;
  if (/HTTP 403|scope/i.test(out)) return `${line} — try: gh auth refresh -h github.com -s ${t.type === "org" ? "admin:org_hook" : "admin:repo_hook"}`;
  return line;
}

/** Why a delivery failed, in words. */
export function deliveryHint(d: { status: string; code: number }): string {
  if (d.code === 401) return "the hub rejected the signature: the hook's secret differs from the hub's GITHUB_WEBHOOK_SECRET";
  if (d.code === 404) return "the hook URL doesn't reach the hub's /github path";
  if (d.code === 500) return "the hub has no GITHUB_WEBHOOK_SECRET set";
  if (d.code === 0) return `GitHub couldn't connect (${d.status}): DNS or TLS for the hub isn't ready yet, or the URL is wrong`;
  return `GitHub got HTTP ${d.code} (${d.status})`;
}

// ---- the hub --------------------------------------------------------------------------------

/** `ghwh` is the old name of the version field; hubs send both. */
export type Health = { "gh-live"?: string; ghwh: string; secrets: { GITHUB_WEBHOOK_SECRET: boolean; STREAM_KEY: boolean }; publicEvents: boolean; features?: string[] };

export async function health(base: string, timeoutMs = 10_000): Promise<Health | string> {
  try {
    const r = await fetch(`${base}/`, { signal: AbortSignal.timeout(timeoutMs) });
    const text = await r.text();
    try {
      const j = JSON.parse(text);
      if (j?.["gh-live"] || j?.ghwh) return { ...j, ghwh: j["gh-live"] ?? j.ghwh } as Health;
    } catch { /* not ours */ }
    return `HTTP ${r.status}: not a gh-live hub (${text.slice(0, 80).trim()})`;
  } catch (e: any) {
    const cause = e?.cause?.code ?? e?.cause?.message;
    return e?.name === "TimeoutError" ? `no answer in ${timeoutMs / 1000}s` : `${e?.message ?? e}${cause ? ` (${cause})` : ""}`;
  }
}

/** Call one MCP tool on the hub. */
export async function mcpCall(base: string, key: string | undefined, name: string, args: Record<string, unknown>, timeoutMs = 70_000): Promise<{ events: any[]; next_since: number; last: number }> {
  const r = await fetch(mcpUrl(base), {
    method: "POST",
    headers: { "content-type": "application/json", accept: "application/json, text/event-stream", ...(key ? { authorization: `Bearer ${key}` } : {}) },
    body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: args } }),
    signal: AbortSignal.timeout(timeoutMs),
  });
  const j: any = await r.json().catch(() => null);
  if (!r.ok || j?.error) throw new Error(j?.error?.message ?? `HTTP ${r.status}`);
  return j.result.structuredContent;
}

/** Call the hub's admin API (GitHub Apps), authorized with the webhook secret. */
export async function hubAdmin(base: string, secret: string, method: string, path: string, body?: unknown): Promise<any> {
  const r = await fetch(`${base}${path}`, {
    method,
    headers: { authorization: `Bearer ${secret}`, ...(body !== undefined ? { "content-type": "application/json" } : {}) },
    body: body !== undefined ? JSON.stringify(body) : undefined,
    signal: AbortSignal.timeout(60_000),
  });
  const j: any = await r.json().catch(() => null);
  if (r.status === 404 && !j?.error) throw new Error("this hub predates GitHub App support: redeploy it first (gh-live setup --deploy)");
  if (!r.ok) throw new Error(j?.error ?? `HTTP ${r.status}`);
  return j;
}

/** "user" or "org", from GitHub's public API (no token needed). */
export async function ownerType(owner: string): Promise<"user" | "org" | null> {
  const viaGh = await gh([`users/${owner}`, "--jq", ".type"]);
  const type = viaGh.ok ? viaGh.out.trim() : await fetch(`https://api.github.com/users/${encodeURIComponent(owner)}`, { headers: { "user-agent": "gh-live-setup" } })
    .then(r => (r.ok ? r.json() : null)).then((j: any) => j?.type ?? "").catch(() => "");
  return type === "Organization" ? "org" : type === "User" ? "user" : null;
}

/** Open a URL in a browser: $GH_LIVE_BROWSER (a command, or "none" to only print it), else the system opener. */
export async function openUrl(url: string): Promise<boolean> {
  const custom = envVar("BROWSER") ?? process.env.BROWSER;
  if (custom === "none") return false;
  const cmd = custom ? custom.split(/\s+/) : process.platform === "darwin" ? ["open"] : process.platform === "win32" ? ["cmd", "/c", "start", ""] : ["xdg-open"];
  return (await run(cmd[0], [...cmd.slice(1), url])).code === 0;
}

export const sleep = (ms: number) => new Promise(r => setTimeout(r, ms));
export const exists = existsSync;
