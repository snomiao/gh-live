// The Worker's entry and its Durable Object, with stand-ins for what workerd provides (cloudflare:workers, the
// WebSocket pair, SQLite storage): the hub says its version and protocol (docs/protocol.md "Versions"), and serves
// clients that send their version (User-Agent: gh-live/<version>) and clients that send none alike.
import { Database } from "bun:sqlite";
import { expect, mock, test } from "bun:test";

mock.module("cloudflare:workers", () => ({
  DurableObject: class {
    ctx: unknown;
    env: unknown;
    constructor(ctx: unknown, env: unknown) {
      this.ctx = ctx;
      this.env = env;
    }
  },
}));

class Socket {
  sent: string[] = [];
  closed: [number, string] | null = null;
  private att: unknown;
  send(m: string) { this.sent.push(m); }
  close(code: number, reason: string) { this.closed = [code, reason]; }
  serializeAttachment(a: unknown) { this.att = structuredClone(a); }
  deserializeAttachment() { return structuredClone(this.att); }
}
Object.assign(globalThis, {
  WebSocketPair: class { 0 = new Socket(); 1 = new Socket(); },
  WebSocketRequestResponsePair: class { constructor(readonly request: string, readonly response: string) {} },
});

const { default: worker, Hub } = await import("./index.ts");
const { PROTOCOL, VERSION } = await import("./common.ts");

/** A hub with in-memory storage, and the Env that routes to it. */
function hub() {
  const db = new Database(":memory:");
  const sockets: Socket[] = [];
  const ctx = {
    setWebSocketAutoResponse() {},
    acceptWebSocket(ws: Socket) { sockets.push(ws); },
    getWebSockets: () => sockets,
    storage: {
      setAlarm: async () => {},
      sql: {
        exec(query: string, ...args: any[]) {
          const rows = db.query(query).all(...args) as any[];
          return { toArray: () => rows, one: () => rows[0], [Symbol.iterator]: () => rows[Symbol.iterator]() };
        },
      },
    },
  };
  const env: any = { GITHUB_WEBHOOK_SECRET: "s", STREAM_KEY: "k", PUBLIC_EVENTS: "false" };
  const object = new Hub(ctx as any, env);
  env.HUB = { idFromName: () => "github", get: () => object };
  return { object, env, sockets };
}

const AGENT = { "user-agent": "gh-live/0.4.0" };

test("/ reports the hub's version and protocol, to clients with and without a version of their own", async () => {
  const { env } = hub();
  for (const headers of [{}, AGENT]) {
    const res = await worker.fetch(new Request("https://hooks.example.com/", { headers }), env);
    expect(res.status).toBe(200);
    expect(await res.json()).toMatchObject({ "gh-live": VERSION, ghwh: VERSION, protocol: PROTOCOL });
  }
  expect(PROTOCOL).toBe(1);
});

test("the stream: the 101 response and hello carry the version and protocol, with or without the client's", async () => {
  for (const headers of [{}, AGENT]) {
    const { env, sockets } = hub();
    await env.HUB.get().record("d1", { kind: "pr", action: "opened", repo: "acme/app", private: true, sender: "bob" });
    const res = await worker.fetch(new Request("https://hooks.example.com/github/stream", { headers: { upgrade: "websocket", ...headers } }), env);
    expect(res.status).toBe(101);
    expect(res.headers.get("x-gh-live-version")).toBe(VERSION);
    expect(res.headers.get("x-gh-live-protocol")).toBe(String(PROTOCOL));
    const [ws] = sockets;
    await env.HUB.get().webSocketMessage(ws, JSON.stringify({ auth: "k", since: 0, all: true }));
    expect(ws.closed).toBeNull();
    expect(ws.sent.map(m => JSON.parse(m))).toEqual([
      { type: "event", seq: 1, at: expect.any(Number), event: { kind: "pr", action: "opened", repo: "acme/app", private: true, sender: "bob" } },
      { type: "hello", last: 1, first: 1, more: false, version: VERSION, protocol: PROTOCOL, epoch: expect.any(String) },
    ]);
  }
});

test("MCP answers clients with and without a version alike", async () => {
  const { env } = hub();
  const init = (headers: Record<string, string>) =>
    worker.fetch(new Request("https://hooks.example.com/mcp", {
      method: "POST",
      headers: { "content-type": "application/json", authorization: "Bearer k", ...headers },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2025-06-18" } }),
    }), env).then(r => r.json());
  const without = await init({});
  expect(without.result.serverInfo.version).toBe(VERSION);
  expect(await init(AGENT)).toEqual(without);
});
