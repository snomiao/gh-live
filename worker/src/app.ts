// GitHub Apps, held by the hub. The hub creates an app per owner (GitHub's manifest flow), keeps its private key
// in Durable Object storage, points the app's webhook at /github with the hub's own GITHUB_WEBHOOK_SECRET, and
// redelivers deliveries that failed (on a cron). No client machine holds an app key, and none has to be online
// for any of this.
//
//   POST /admin/apps            {owner, type: "user"|"org"} → {url}: open url in a browser to create the app
//   GET  /admin/apps            the apps, their installations and recent deliveries (never keys)
//   POST /admin/apps/sync       set every app's webhook URL and secret to this hub's (after rotating the secret)
//   POST /admin/redeliver       redeliver failed deliveries now (the cron does it every few minutes)
//   GET  /app/new?state=S       auto-submits the app manifest to GitHub
//   GET  /app/callback          GitHub's redirect after "Create GitHub App": swap the code for the key, then install
//   GET  /app/installed         where GitHub sends you after installing (the manifest's setup_url)
//
// /admin/* takes `Authorization: Bearer <GITHUB_WEBHOOK_SECRET>`: whoever can hook repos to this hub can manage its apps.
import { GITHUB_EVENTS } from "./events.ts";
import type { Env } from "./common.ts";
import type { Hub } from "./index.ts";

const API = "https://api.github.com";
const STATE_TTL = 3_600_000;           // a started app flow stays usable for an hour (GitHub's code does too)
const REDELIVER_WINDOW = 3 * 86_400_000; // GitHub only redelivers deliveries from the last 3 days
const MAX_TRIES = 3, MAX_PER_RUN = 25, PAGES = 3;

export type OwnerType = "user" | "org";
/** One app as stored: `key` is the PKCS#8 private key, base64 DER. */
export type AppRow = { id: number; slug: string; owner: string; owner_type: OwnerType; html_url: string; key: string; created_at: number };
export type Delivery = { id: number; guid: string; delivered_at: string; status_code: number; status?: string; event: string; action?: string | null };

/** Read access to what gh-live streams, nothing more. */
export const PERMISSIONS = { metadata: "read", contents: "read", pull_requests: "read", issues: "read", checks: "read", actions: "read" };
/** App names are global on GitHub and at most 34 characters. GitHub's form lets you change a taken one. */
export const appName = (owner: string) => `gh-live-${owner}`.slice(0, 34);

export function manifest(hub: string, owner: string) {
  return {
    name: appName(owner),
    url: hub,
    description: `Sends GitHub events from ${owner}'s repos to the gh-live hub at ${new URL(hub).host}.`,
    hook_attributes: { url: `${hub}/github`, active: true },
    redirect_url: `${hub}/app/callback`,
    setup_url: `${hub}/app/installed`,
    setup_on_update: true,
    public: false,
    default_permissions: PERMISSIONS,
    default_events: GITHUB_EVENTS,
  };
}

export const newAppUrl = (owner: string, type: OwnerType, state: string) =>
  `https://github.com/${type === "org" ? `organizations/${encodeURIComponent(owner)}/` : ""}settings/apps/new?state=${encodeURIComponent(state)}`;

// ---- keys and JWTs --------------------------------------------------------------------------

const b64 = (b: Uint8Array) => btoa(String.fromCharCode(...b));
const unb64 = (s: string) => Uint8Array.from(atob(s), c => c.charCodeAt(0));
const b64url = (b: Uint8Array) => b64(b).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");

function derLength(n: number): number[] {
  if (n < 0x80) return [n];
  const out: number[] = [];
  for (; n; n >>= 8) out.unshift(n & 0xff);
  return [0x80 | out.length, ...out];
}

/** GitHub hands out PKCS#1 ("BEGIN RSA PRIVATE KEY"); Web Crypto wants PKCS#8. Returns base64 PKCS#8 DER. */
export function pemToPkcs8(pem: string): string {
  const der = unb64(pem.replace(/-----[^-]+-----/g, "").replace(/\s+/g, ""));
  if (!/BEGIN RSA PRIVATE KEY/.test(pem)) return b64(der);
  // PrivateKeyInfo ::= SEQUENCE { INTEGER 0, SEQUENCE { rsaEncryption OID, NULL }, OCTET STRING pkcs1 }
  const head = [0x02, 0x01, 0x00, 0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00, 0x04, ...derLength(der.length)];
  const out = new Uint8Array([0x30, ...derLength(head.length + der.length), ...head, ...der]);
  return b64(out);
}

/** The JWT an app authenticates as itself with (10 minutes, backdated a minute for clock skew). */
export async function appJwt(app: Pick<AppRow, "id" | "key">, now = Date.now()): Promise<string> {
  const key = await crypto.subtle.importKey("pkcs8", unb64(app.key), { name: "RSASSA-PKCS1-v1_5", hash: "SHA-256" }, false, ["sign"]);
  const iat = Math.floor(now / 1000) - 60;
  const part = (o: unknown) => b64url(new TextEncoder().encode(JSON.stringify(o)));
  const data = `${part({ alg: "RS256", typ: "JWT" })}.${part({ iat, exp: iat + 600, iss: String(app.id) })}`;
  return `${data}.${b64url(new Uint8Array(await crypto.subtle.sign("RSASSA-PKCS1-v1_5", key, new TextEncoder().encode(data))))}`;
}

async function github(path: string, opts: { jwt?: string; method?: string; body?: unknown } = {}): Promise<{ status: number; data: any; next: string | null }> {
  const r = await fetch(path.startsWith("https://") ? path : `${API}${path}`, {
    method: opts.method ?? "GET",
    headers: {
      accept: "application/vnd.github+json", "user-agent": "gh-live-hub", "x-github-api-version": "2022-11-28",
      ...(opts.jwt ? { authorization: `Bearer ${opts.jwt}` } : {}),
      ...(opts.body !== undefined ? { "content-type": "application/json" } : {}),
    },
    body: opts.body !== undefined ? JSON.stringify(opts.body) : undefined,
  });
  const text = await r.text();
  let data: any = text;
  try { data = JSON.parse(text); } catch { /* not json */ }
  const next = /<([^>]+)>;\s*rel="next"/.exec(r.headers.get("link") ?? "")?.[1] ?? null;
  return { status: r.status, data, next };
}
const ghError = (r: { status: number; data: any }) => `GitHub said HTTP ${r.status}${r.data?.message ? `: ${r.data.message}` : ""}`;

/** Point the app's webhook at this hub, signed with the hub's secret. */
export async function syncHook(app: AppRow, hub: string, secret: string): Promise<string | null> {
  const r = await github("/app/hook/config", { jwt: await appJwt(app), method: "PATCH", body: { url: `${hub}/github`, content_type: "json", secret, insecure_ssl: "0" } });
  return r.status === 200 ? null : ghError(r);
}

// ---- redelivery -----------------------------------------------------------------------------

/**
 * Which deliveries to retry: for every delivery (guid) that never got a 2xx, its newest attempt, unless it's
 * older than GitHub's 3-day window or we already retried it MAX_TRIES times. Newest first.
 * Pings are left out: GitHub won't redeliver them (404), and the one that fails is the app's creation ping,
 * signed with GitHub's own secret before the hub set its own.
 */
export function toRedeliver(list: Delivery[], tries: Record<string, number>, now = Date.now()): Delivery[] {
  const byGuid = new Map<string, Delivery[]>();
  for (const d of list) byGuid.set(d.guid, [...(byGuid.get(d.guid) ?? []), d]);
  const out: Delivery[] = [];
  for (const [guid, attempts] of byGuid) {
    if (attempts[0].event === "ping") continue;
    if (attempts.some(a => a.status_code >= 200 && a.status_code < 300)) continue;
    if ((tries[guid] ?? 0) >= MAX_TRIES) continue;
    const newest = attempts.reduce((a, b) => (Date.parse(b.delivered_at) > Date.parse(a.delivered_at) ? b : a));
    if (now - Date.parse(newest.delivered_at) > REDELIVER_WINDOW) continue;
    out.push(newest);
  }
  return out.sort((a, b) => Date.parse(b.delivered_at) - Date.parse(a.delivered_at));
}

async function deliveries(jwt: string, pages = PAGES): Promise<Delivery[]> {
  const out: Delivery[] = [];
  let url: string | null = "/app/hook/deliveries?per_page=100";
  for (let i = 0; url && i < pages; i++) {
    const r = await github(url, { jwt });
    if (r.status !== 200 || !Array.isArray(r.data)) break;
    out.push(...r.data);
    url = r.next;
  }
  return out;
}

/** Retry failed deliveries of every app. The hub stores each delivery once, so a retry never duplicates an event. */
export async function redeliverAll(hub: DurableObjectStub<Hub>): Promise<{ app: string; retried: number; refused: string[]; error?: string }[]> {
  const results = [];
  for (const app of await hub.apps()) {
    try {
      const jwt = await appJwt(app);
      const plan = toRedeliver(await deliveries(jwt), await hub.redeliveryTries()).slice(0, MAX_PER_RUN);
      let retried = 0;
      const refused: string[] = [];
      for (const d of plan) {
        await hub.noteRedelivery(d.guid);
        const r = await github(`/app/hook/deliveries/${d.id}/attempts`, { jwt, method: "POST" });
        if (r.status === 202) retried++;
        else refused.push(`${d.event} ${d.guid}: ${ghError(r)}`);
      }
      results.push({ app: app.slug, retried, refused });
    } catch (e: any) {
      results.push({ app: app.slug, retried: 0, refused: [], error: String(e?.message ?? e) });
    }
  }
  return results;
}

// ---- routes ---------------------------------------------------------------------------------

function sameSecret(a: string, b: string): boolean {
  if (!a || a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i++) diff |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return diff === 0;
}

const json = (data: unknown, status = 200) => Response.json(data, { status });
const esc = (s: string) => s.replace(/[&<>"']/g, c => `&#${c.charCodeAt(0)};`);
function page(title: string, body: string, status = 200): Response {
  return new Response(
    `<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>${esc(title)}</title>` +
    `<style>body{font:16px/1.5 system-ui,sans-serif;max-width:40em;margin:3em auto;padding:0 16px;color:#1f2328;background:#fff}` +
    `@media(prefers-color-scheme:dark){body{color:#e6edf3;background:#0d1117}}code{font-size:90%}</style>` +
    `<h1>${esc(title)}</h1>${body}`,
    { status, headers: { "content-type": "text/html; charset=utf-8", "cache-control": "no-store", "referrer-policy": "no-referrer" } },
  );
}

export async function handleApp(req: Request, env: Env, hub: DurableObjectStub<Hub>, path: string): Promise<Response> {
  const url = new URL(req.url), origin = url.origin;

  if (path.startsWith("/admin/")) {
    const auth = req.headers.get("authorization")?.replace(/^Bearer\s+/i, "") ?? "";
    if (!env.GITHUB_WEBHOOK_SECRET || !sameSecret(auth, env.GITHUB_WEBHOOK_SECRET)) return json({ error: "unauthorized: use the webhook secret" }, 401);

    if (path === "/admin/apps" && req.method === "POST") {
      const body: any = await req.json().catch(() => ({}));
      const owner = String(body?.owner ?? "");
      const type: OwnerType = body?.type === "org" ? "org" : "user";
      if (!/^[A-Za-z0-9](?:[A-Za-z0-9-]{0,38})$/.test(owner)) return json({ error: "owner must be a GitHub login" }, 400);
      const state = await hub.startApp(owner, type);
      return json({ url: `${origin}/app/new?state=${state}`, expiresIn: STATE_TTL / 1000 });
    }
    if (path === "/admin/apps" && req.method === "GET") {
      const apps = [];
      for (const app of await hub.apps()) {
        const base = { id: app.id, slug: app.slug, owner: app.owner, ownerType: app.owner_type, url: app.html_url };
        try {
          const jwt = await appJwt(app);
          const inst = await github("/app/installations?per_page=100", { jwt });
          const dels = await github("/app/hook/deliveries?per_page=30", { jwt });
          const recent: Delivery[] = Array.isArray(dels.data) ? dels.data : [];
          const tries = await hub.redeliveryTries();
          // Failed and never answered 2xx: still being retried, or given up on (MAX_TRIES spent).
          const failed = toRedeliver(recent, {});
          apps.push({
            ...base,
            installations: Array.isArray(inst.data)
              ? inst.data.map((i: any) => ({ id: i.id, account: i.account?.login, selection: i.repository_selection, suspended: !!i.suspended_at, settings: i.html_url }))
              : [],
            lastDelivery: recent[0] ? { event: recent[0].event, action: recent[0].action, code: recent[0].status_code, at: recent[0].delivered_at } : null,
            failing: failed.filter(f => (tries[f.guid] ?? 0) < MAX_TRIES).length,
            gaveUp: failed.filter(f => (tries[f.guid] ?? 0) >= MAX_TRIES).map(f => ({ event: f.event, action: f.action ?? null, code: f.status_code, at: f.delivered_at })),
            ...(inst.status !== 200 ? { error: ghError(inst) } : {}),
          });
        } catch (e: any) {
          apps.push({ ...base, installations: [], lastDelivery: null, failing: 0, gaveUp: [], error: String(e?.message ?? e) });
        }
      }
      return json({ apps });
    }
    if (path === "/admin/apps/sync" && req.method === "POST") {
      const results = [];
      for (const app of await hub.apps()) results.push({ app: app.slug, error: await syncHook(app, origin, env.GITHUB_WEBHOOK_SECRET).catch(e => String(e)) });
      return json({ results });
    }
    if (path === "/admin/redeliver" && req.method === "POST") return json({ results: await redeliverAll(hub) });
    return json({ error: "not found" }, 404);
  }

  if (path === "/app/new") {
    const pending = await hub.peekAppState(url.searchParams.get("state") ?? "");
    if (!pending) return page("Link expired", "<p>This link is old or was already used. Run <code>gh-live setup</code> again for a new one.</p>", 410);
    const m = manifest(origin, pending.owner);
    return page(
      "Create the GitHub App",
      `<form id="f" method="post" action="${esc(newAppUrl(pending.owner, pending.type, pending.state))}">` +
      `<input type="hidden" name="manifest" value="${esc(JSON.stringify(m))}">` +
      `<p>GitHub will show a form for the app <b>${esc(m.name)}</b> on <b>${esc(pending.owner)}</b>, with this hub's webhook and ` +
      `read-only access filled in. Click <b>Create GitHub App</b> there, then pick the repos to install it on.</p>` +
      `<p>If GitHub asks you to confirm access first and then shows an empty form, come back here and click Continue again.</p>` +
      `<button>Continue to GitHub</button></form><script>document.getElementById("f").submit()</script>`,
    );
  }

  if (path === "/app/callback") {
    const code = url.searchParams.get("code") ?? "";
    const pending = await hub.takeAppState(url.searchParams.get("state") ?? "");
    if (!pending || !/^[\w-]+$/.test(code)) return page("Link expired", "<p>This app flow is old or was already finished. Run <code>gh-live setup</code> again.</p>", 410);
    const conv = await github(`/app-manifests/${code}/conversions`, { method: "POST" });
    if (conv.status !== 201 || !conv.data?.pem) return page("Couldn't finish", `<p>${esc(ghError(conv))}</p>`, 502);
    const a = conv.data;
    // GitHub's generated webhook secret and the OAuth client secret are dropped: the hub signs with its own secret.
    const app: AppRow = {
      id: Number(a.id), slug: String(a.slug), owner: String(a.owner?.login ?? pending.owner),
      owner_type: a.owner?.type === "Organization" ? "org" : "user", html_url: String(a.html_url), key: pemToPkcs8(String(a.pem)), created_at: Date.now(),
    };
    await hub.saveApp(app);
    const err = await syncHook(app, origin, env.GITHUB_WEBHOOK_SECRET);
    if (err) return page("App created, webhook not set", `<p>The app <b>${esc(app.slug)}</b> exists and the hub has its key, but setting its webhook failed: ${esc(err)}.</p><p>Run <code>gh-live setup --doctor</code> to retry.</p>`, 502);
    return Response.redirect(`${app.html_url}/installations/new`, 302);
  }

  if (path === "/app/installed") {
    return page("Installed", "<p>GitHub events from the repos you picked now reach this hub. You can close this tab; <code>gh-live setup</code> sees the install by itself.</p>" +
      "<p>To change which repos are covered later, open the app's installation settings on GitHub (Settings → Applications).</p>");
  }
  return new Response("not found", { status: 404 });
}
