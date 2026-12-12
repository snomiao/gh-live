// gh-live (formerly ghwh): GitHub webhooks → a Durable Object log → a WebSocket stream and an MCP endpoint, so agents
// and scripts get PR/issue events in seconds without opening a port.
//
//   POST /github           GitHub's payload URL. Signature-checked; kept events are stored once per
//                          X-GitHub-Delivery (the last KEEP of them).
//   GET  /github/stream    WebSocket. First frame {"auth": STREAM_KEY, "since": <seq>, "all": true};
//                          the hub replays newer events, sends {"type":"hello","last":N,"first":M,"more":bool,
//                          "version":V,"protocol":P,"epoch":E}, then pushes each new one as {"type":"event","seq":N,"at":MS,"event":{…}}
//                          (at: when the hub received it, unix ms).
//                          The 101 response carries the version and protocol too (x-gh-live-version,
//                          x-gh-live-protocol). Clients may say theirs (gh-live sends User-Agent: gh-live/<version>).
//                          - Without "all": only the classic kinds (PR/issue lifecycle, ping).
//                          - "touch": true (or "touch" in "kinds"): also the `touch` kind (edits, assignees,
//                            runs starting…). Never sent otherwise, and never by /mcp.
//                          - "epoch": random id of this log, fixed when its storage is created. A new
//                            epoch means the log was reset, even if its seqs have grown past yours.
//                          - Without "auth", when PUBLIC_EVENTS is on: only events from public repos.
//                          - "more": the replay stopped at REPLAY events; reconnect from the last seq.
//                          - "first": the oldest seq still kept (0 when empty). since < first-1 means
//                            events after `since` were dropped before this client read them.
//   POST /mcp              MCP (Streamable HTTP, JSON responses), Bearer STREAM_KEY (or none, for
//                          public events when PUBLIC_EVENTS is on). Tools: list_events, wait_events.
//   /admin/*, /app/*       GitHub Apps the hub creates and holds the keys of (see app.ts). A cron retries
//                          their failed deliveries.
//
// Secrets (wrangler secret put): GITHUB_WEBHOOK_SECRET, STREAM_KEY. Var: PUBLIC_EVENTS ("true" to serve
// public-repo events without a key).
import { DurableObject } from "cloudflare:workers";
import { ensureEpoch, helloFrame, selectEvents, summarize, verifyGithubSignature, visibleTo, wantsTouch, type Filter, type FirstFrame, type HookEvent } from "./events.ts";
import { handleMcp } from "./mcp.ts";
import { handleApp, redeliverAll, type AppRow, type OwnerType } from "./app.ts";

import { PROTOCOL, publicEnabled, VERSION, versionHeaders, type Access, type Env, type Row } from "./common.ts";

const KEEP = 1000;     // events kept for replay
const REPLAY = 500;    // at most this many replayed per WebSocket connect
const MAX_PUBLIC = 200; // keyless sockets at once

/** Per-socket state, kept across hibernation. Sockets from before `access`/`all` existed were keyed classic clients. */
type Att = { authed: boolean; at: number; access?: Access; all?: boolean; touch?: boolean };
const visible = (a: Att, ev: HookEvent) => visibleTo(a, ev);

export default {
  async fetch(req: Request, env: Env): Promise<Response> {
    const url = new URL(req.url);
    const path = url.pathname.replace(/\/+$/, "") || "/";
    const hub = env.HUB.get(env.HUB.idFromName("github"));
    if (path === "/github/stream") {
      if (req.headers.get("upgrade")?.toLowerCase() !== "websocket") return new Response("expected websocket", { status: 426 });
      return hub.fetch(req);
    }
    if (path === "/mcp") return handleMcp(req, env, hub);
    if (path.startsWith("/admin/") || path.startsWith("/app/")) return handleApp(req, env, hub, path);
    if (path === "/github" && req.method === "POST") {
      if (!env.GITHUB_WEBHOOK_SECRET) return new Response("GITHUB_WEBHOOK_SECRET is not set", { status: 500 });
      const body = await req.arrayBuffer();
      if (!(await verifyGithubSignature(env.GITHUB_WEBHOOK_SECRET, req.headers.get("x-hub-signature-256"), body)))
        return new Response("bad signature", { status: 401 });
      let payload: unknown;
      try { payload = JSON.parse(new TextDecoder().decode(body)); } catch { return new Response("bad json", { status: 400 }); }
      const ev = summarize(req.headers.get("x-github-event"), payload);
      if (!ev) return new Response("ignored", { status: 202 });
      const seq = await hub.record(req.headers.get("x-github-delivery") ?? crypto.randomUUID(), ev);
      return new Response(seq ? `stored ${seq}` : "duplicate", { status: 202 });
    }
    if (path === "/" || path === "/github") {
      // Health check for `gh-live setup`: says whether both secrets are in place, never their values.
      // "ghwh" repeats the version under the old name, for setup and clients from before the rename.
      return Response.json({ "gh-live": VERSION, ghwh: VERSION, protocol: PROTOCOL, secrets: { GITHUB_WEBHOOK_SECRET: !!env.GITHUB_WEBHOOK_SECRET, STREAM_KEY: !!env.STREAM_KEY }, publicEvents: publicEnabled(env), features: ["apps"] });
    }
    return new Response("not found", { status: 404 });
  },

  /** Cron: retry the GitHub Apps' failed deliveries, so events lost while the hub was down still arrive. */
  async scheduled(_c: ScheduledController, env: Env, ctx: ExecutionContext): Promise<void> {
    ctx.waitUntil(redeliverAll(env.HUB.get(env.HUB.idFromName("github"))));
  },
};

export class Hub extends DurableObject<Env> {
  /** Pending wait_events calls, woken by record(). */
  private waiters = new Set<() => void>();
  /** Identifies this log (see ensureEpoch); sent in every hello. */
  private epoch: string;

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
    this.ctx.storage.sql.exec("CREATE TABLE IF NOT EXISTS events (seq INTEGER PRIMARY KEY AUTOINCREMENT, delivery TEXT UNIQUE, at INTEGER, body TEXT)");
    this.ctx.storage.sql.exec("CREATE TABLE IF NOT EXISTS apps (id INTEGER PRIMARY KEY, slug TEXT, owner TEXT, owner_type TEXT, html_url TEXT, key TEXT, created_at INTEGER)");
    this.ctx.storage.sql.exec("CREATE TABLE IF NOT EXISTS app_states (state TEXT PRIMARY KEY, owner TEXT, owner_type TEXT, at INTEGER)");
    this.ctx.storage.sql.exec("CREATE TABLE IF NOT EXISTS redeliveries (guid TEXT PRIMARY KEY, tries INTEGER, at INTEGER)");
    this.epoch = ensureEpoch((q, ...b) => this.ctx.storage.sql.exec(q, ...(b as any[])));
  }

  // ---- GitHub Apps (app.ts): keys stay in this object's storage ----

  /** Begin an app flow; the state is good for an hour. */
  startApp(owner: string, type: OwnerType): string {
    const state = [...crypto.getRandomValues(new Uint8Array(16))].map(b => b.toString(16).padStart(2, "0")).join("");
    this.ctx.storage.sql.exec("DELETE FROM app_states WHERE at < ?", Date.now() - 3_600_000);
    this.ctx.storage.sql.exec("INSERT INTO app_states (state, owner, owner_type, at) VALUES (?, ?, ?, ?)", state, owner, type, Date.now());
    return state;
  }
  peekAppState(state: string): { state: string; owner: string; type: OwnerType } | null {
    const r = this.ctx.storage.sql.exec<{ owner: string; owner_type: OwnerType }>("SELECT owner, owner_type FROM app_states WHERE state = ? AND at >= ?", state, Date.now() - 3_600_000).toArray()[0];
    return r ? { state, owner: r.owner, type: r.owner_type } : null;
  }
  /** Like peekAppState, but the state can't be used again. */
  takeAppState(state: string): { state: string; owner: string; type: OwnerType } | null {
    const r = this.peekAppState(state);
    this.ctx.storage.sql.exec("DELETE FROM app_states WHERE state = ?", state);
    return r;
  }
  saveApp(a: AppRow): void {
    this.ctx.storage.sql.exec("INSERT OR REPLACE INTO apps (id, slug, owner, owner_type, html_url, key, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
      a.id, a.slug, a.owner, a.owner_type, a.html_url, a.key, a.created_at);
  }
  apps(): AppRow[] {
    return this.ctx.storage.sql.exec<AppRow>("SELECT id, slug, owner, owner_type, html_url, key, created_at FROM apps ORDER BY created_at").toArray();
  }
  redeliveryTries(): Record<string, number> {
    this.ctx.storage.sql.exec("DELETE FROM redeliveries WHERE at < ?", Date.now() - 4 * 86_400_000);
    return Object.fromEntries(this.ctx.storage.sql.exec<{ guid: string; tries: number }>("SELECT guid, tries FROM redeliveries").toArray().map(r => [r.guid, r.tries]));
  }
  noteRedelivery(guid: string): void {
    this.ctx.storage.sql.exec("INSERT INTO redeliveries (guid, tries, at) VALUES (?, 1, ?) ON CONFLICT(guid) DO UPDATE SET tries = tries + 1, at = excluded.at", guid, Date.now());
  }

  async fetch(_req: Request): Promise<Response> {
    const pair = new WebSocketPair();
    this.ctx.acceptWebSocket(pair[1]);
    pair[1].serializeAttachment({ authed: false, at: Date.now() });
    await this.ctx.storage.setAlarm(Date.now() + 5_000); // drop sockets that never authenticate
    return new Response(null, { status: 101, webSocket: pair[0], headers: versionHeaders() });
  }

  async webSocketMessage(ws: WebSocket, msg: string | ArrayBuffer): Promise<void> {
    if ((ws.deserializeAttachment() as Att).authed) return;
    let hello: FirstFrame = {};
    try { hello = JSON.parse(String(msg)) ?? {}; } catch { /* not json */ }
    let access: Access;
    if (hello.auth !== undefined) {
      if (!this.env.STREAM_KEY || hello.auth !== this.env.STREAM_KEY) { ws.close(4001, "unauthorized"); return; }
      access = "key";
    } else {
      if (!publicEnabled(this.env)) { ws.close(4001, "unauthorized"); return; }
      const open = this.ctx.getWebSockets().filter(w => (w.deserializeAttachment() as Att).access === "public").length;
      if (open >= MAX_PUBLIC) { ws.close(1013, "too many keyless clients, try later"); return; }
      access = "public";
    }
    const att: Att = { authed: true, at: Date.now(), access, all: hello.all === true, touch: wantsTouch(hello) };
    ws.serializeAttachment(att);
    // Replay the visible events after `since`. Everything here is synchronous, so no new event can
    // slip in between the replay and the hello: a client told more=false has all it can see up to `last`.
    const since = Number.isFinite(hello.since) ? Number(hello.since) : 0;
    let sent = 0, more = false;
    for (const r of this.ctx.storage.sql.exec<{ seq: number; at: number; body: string }>("SELECT seq, at, body FROM events WHERE seq > ? ORDER BY seq", since)) {
      if (!visible(att, JSON.parse(r.body))) continue;
      if (sent === REPLAY) { more = true; break; }
      ws.send(frame(r.seq, r.at, r.body));
      sent++;
    }
    ws.send(helloFrame(this.last(), this.first(), more, this.epoch, VERSION, PROTOCOL));
  }

  async alarm(): Promise<void> {
    for (const ws of this.ctx.getWebSockets()) {
      const a = ws.deserializeAttachment() as { authed: boolean; at: number };
      if (!a.authed && Date.now() - a.at >= 5_000) ws.close(4001, "auth timeout");
    }
  }

  /** Store one event (once per delivery id) and push it to every authenticated socket and waiter. */
  async record(delivery: string, ev: HookEvent): Promise<number | null> {
    const body = JSON.stringify(ev);
    const at = Date.now();
    const row = this.ctx.storage.sql.exec<{ seq: number }>("INSERT OR IGNORE INTO events (delivery, at, body) VALUES (?, ?, ?) RETURNING seq", delivery, at, body).toArray()[0];
    if (!row) return null;
    this.ctx.storage.sql.exec("DELETE FROM events WHERE seq <= ?", row.seq - KEEP);
    for (const ws of this.ctx.getWebSockets()) {
      const a = ws.deserializeAttachment() as Att;
      if (a.authed && visible(a, ev)) { try { ws.send(frame(row.seq, at, body)); } catch { /* closing */ } }
    }
    for (const wake of this.waiters) wake();
    return row.seq;
  }

  last(): number {
    return this.ctx.storage.sql.exec<{ seq: number }>("SELECT COALESCE(MAX(seq), 0) AS seq FROM events").one().seq;
  }

  /** The oldest seq still kept (0 when the log is empty). */
  first(): number {
    return this.ctx.storage.sql.exec<{ seq: number }>("SELECT COALESCE(MIN(seq), 0) AS seq FROM events").one().seq;
  }

  /**
   * Matching events after `since`, oldest first, at most `limit`. `next_since` is where to continue:
   * the last event returned when the limit cut the list short, otherwise the last seq looked at.
   */
  query(since: number, filter: Filter, limit: number, access: Access): { events: Row[]; next_since: number } {
    const rows = function* (sql: SqlStorage) {
      for (const r of sql.exec<{ seq: number; body: string }>("SELECT seq, body FROM events WHERE seq > ? ORDER BY seq", since))
        yield { seq: r.seq, event: JSON.parse(r.body) as HookEvent };
    };
    return selectEvents(rows(this.ctx.storage.sql), since, filter, limit, access);
  }

  /** Like query(), but if nothing matches yet, wait up to `timeoutMs` for an event that does. */
  async wait(since: number | null, filter: Filter, limit: number, timeoutMs: number, access: Access): Promise<{ events: Row[]; next_since: number; last: number; first: number }> {
    const last = this.last();
    let from = since === null ? last : since > last ? 0 : since; // since > last: the log was reset, start over
    const deadline = Date.now() + timeoutMs;
    for (;;) {
      const { events, next_since } = this.query(from, filter, limit, access);
      if (events.length || Date.now() >= deadline) return { events, next_since, last: this.last(), first: this.first() };
      from = next_since;
      await new Promise<void>(resolve => {
        const done = () => { clearTimeout(t); this.waiters.delete(done); resolve(); };
        const t = setTimeout(done, Math.max(0, deadline - Date.now()));
        this.waiters.add(done);
      });
    }
  }
}

const frame = (seq: number, at: number, body: string) => `{"type":"event","seq":${seq},"at":${at},"event":${body}}`;
