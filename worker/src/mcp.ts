// POST /mcp: a stateless MCP server (Streamable HTTP transport, plain JSON responses, no sessions).
// Agents that speak MCP get two tools over the same event log the WebSocket serves:
//   wait_events  long-poll: returns as soon as a matching event exists after `since` (or on timeout)
//   list_events  the newest matching events, no waiting
// Auth: `Authorization: Bearer <STREAM_KEY>`. Without it, and only when PUBLIC_EVENTS is on, the tools
// see public repos' events only. A wrong key is always refused.
import { KINDS, type Filter } from "./events.ts";
import { publicEnabled, VERSION, type Access, type Env, type Row } from "./common.ts";
import type { Hub } from "./index.ts";

const PROTOCOLS = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const WAIT_MAX_S = 55;

// `touch` events (edits, assignees, runs starting…) are for stream clients that opt in with `"touch": true`.
// They never reach these tools: KINDS leaves `touch` out of the schema, and matches() drops a touch event unless
// the filter says `touch: true`, which nothing here sets (so `kinds: ["touch"]` returns nothing).
const filterProps = {
  repos: { type: "array", items: { type: "string" }, description: "owner/name or owner/* (any of them). Default: every repo." },
  kinds: { type: "array", items: { type: "string", enum: KINDS }, description: "Default: every kind except ping." },
  actions: { type: "array", items: { type: "string" }, description: "e.g. opened, closed, synchronize, created, submitted, completed, pushed." },
};

const TOOLS = [
  {
    name: "wait_events",
    title: "Wait for GitHub events",
    description:
      "Wait for new GitHub events (PRs, issues, comments, reviews, CI results, default-branch pushes) and return them as soon as one matches, " +
      "or an empty list after timeout_s. Call it in a loop, passing the returned next_since as since, to see every event exactly once.",
    inputSchema: {
      type: "object",
      properties: {
        since: { type: "integer", description: "Return events after this seq (next_since from the previous call). Omit to start from now." },
        ...filterProps,
        limit: { type: "integer", minimum: 1, maximum: 100, default: 20 },
        timeout_s: { type: "integer", minimum: 0, maximum: WAIT_MAX_S, default: 25, description: "How long to wait for a first match." },
      },
    },
    annotations: { readOnlyHint: true, openWorldHint: true },
  },
  {
    name: "list_events",
    title: "List recent GitHub events",
    description: "The newest matching GitHub events the hub still keeps (the last 1000 of all repos), oldest first. Does not wait.",
    inputSchema: {
      type: "object",
      properties: {
        since: { type: "integer", description: "Only events after this seq. Default 0." },
        ...filterProps,
        limit: { type: "integer", minimum: 1, maximum: 200, default: 50 },
      },
    },
    annotations: { readOnlyHint: true, openWorldHint: true },
  },
];

const INSTRUCTIONS =
  "GitHub events from the repos hooked to this hub. Each event has seq (increasing), kind (pr, issue, comment, review, check, push, ping), " +
  "action, repo, url and kind-specific fields. To follow events, call wait_events in a loop and pass next_since back as since. " +
  "first is the oldest seq the hub still keeps: if your since is below first-1, some events were dropped before you read them.";

type Rpc = { jsonrpc?: string; id?: string | number | null; method?: string; params?: any };

const json = (body: unknown, status = 200, headers: Record<string, string> = {}) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json", ...headers } });
const rpcError = (id: Rpc["id"], code: number, message: string, status = 200) => json({ jsonrpc: "2.0", id: id ?? null, error: { code, message } }, status);

export async function handleMcp(req: Request, env: Env, hub: DurableObjectStub<Hub>): Promise<Response> {
  if (req.method !== "POST") return new Response("POST JSON-RPC here (no SSE stream)", { status: 405, headers: { allow: "POST" } });

  const auth = req.headers.get("authorization");
  let access: Access;
  if (auth) {
    const key = auth.replace(/^Bearer\s+/i, "");
    if (!env.STREAM_KEY || key !== env.STREAM_KEY) return rpcError(null, -32001, "unauthorized", 401);
    access = "key";
  } else if (publicEnabled(env)) access = "public";
  else return rpcError(null, -32001, "unauthorized: send Authorization: Bearer <STREAM_KEY>", 401);

  let msg: Rpc;
  try { msg = await req.json(); } catch { return rpcError(null, -32700, "parse error", 400); }
  if (Array.isArray(msg)) return rpcError(null, -32600, "batches are not supported", 400);
  if (!msg || typeof msg.method !== "string") return rpcError(msg?.id, -32600, "invalid request", 400);
  if (msg.id === undefined || msg.id === null) return new Response(null, { status: 202 }); // a notification

  const ok = (result: unknown) => json({ jsonrpc: "2.0", id: msg.id, result });
  switch (msg.method) {
    case "initialize": {
      const asked = msg.params?.protocolVersion;
      return ok({
        protocolVersion: PROTOCOLS.includes(asked) ? asked : PROTOCOLS[1],
        capabilities: { tools: { listChanged: false } },
        serverInfo: { name: "gh-live", title: "GitHub webhook events", version: VERSION },
        instructions: INSTRUCTIONS + (access === "public" ? " (No key: public repos only.)" : ""),
      });
    }
    case "ping": return ok({});
    case "tools/list": return ok({ tools: TOOLS });
    case "tools/call": {
      const name = msg.params?.name, a = msg.params?.arguments ?? {};
      const filter: Filter = { repos: strings(a.repos), kinds: strings(a.kinds), actions: strings(a.actions) };
      let out: { events: Row[]; next_since: number; last: number; first: number };
      if (name === "wait_events") {
        const since = Number.isInteger(a.since) ? a.since : null;
        out = await hub.wait(since, filter, clamp(a.limit, 1, 100, 20), clamp(a.timeout_s, 0, WAIT_MAX_S, 25) * 1000, access);
      } else if (name === "list_events") {
        const last = await hub.last();
        const since = Number.isInteger(a.since) && a.since <= last ? a.since : 0;
        const all = await hub.query(since, filter, 1000, access);
        out = { events: all.events.slice(-clamp(a.limit, 1, 200, 50)), next_since: all.next_since, last, first: await hub.first() };
      } else return rpcError(msg.id, -32602, `unknown tool: ${name}`);
      const result = { events: out.events.map(r => ({ seq: r.seq, ...r.event })), next_since: out.next_since, last: out.last, first: out.first };
      return ok({ content: [{ type: "text", text: JSON.stringify(result) }], structuredContent: result });
    }
    default: return rpcError(msg.id, -32601, `method not found: ${msg.method}`);
  }
}

const strings = (v: unknown) => (Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : undefined);
const clamp = (v: unknown, lo: number, hi: number, dflt: number) =>
  Number.isFinite(v) ? Math.min(hi, Math.max(lo, Math.trunc(Number(v)))) : dflt;
