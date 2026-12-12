import { expect, test } from "bun:test";
import { handleMcp } from "./mcp.ts";
import { selectEvents, summarize, type HookEvent } from "./events.ts";

// A hub stub over an in-memory log that uses the same selection code as the Durable Object.
const repository = { full_name: "acme/app", private: false };
const log: { seq: number; event: HookEvent }[] = [
  { seq: 1, event: summarize("pull_request", { action: "edited", repository, pull_request: { number: 7 } })! },
  { seq: 2, event: summarize("pull_request", { action: "opened", repository, pull_request: { number: 7 } })! },
  { seq: 3, event: summarize("workflow_run", { action: "in_progress", repository, workflow_run: { id: 5 } })! },
  { seq: 4, event: summarize("issue_comment", { action: "edited", repository, issue: { number: 7 }, comment: { id: 1 } })! },
];
const hub: any = {
  last: async () => 4,
  first: async () => 1,
  query: async (since: number, filter: any, limit: number, access: any) => selectEvents(log, since, filter, limit, access),
  wait: async (since: number | null, filter: any, limit: number, _timeoutMs: number, access: any) =>
    ({ ...selectEvents(log, since ?? 4, filter, limit, access), last: 4, first: 1 }),
};
const env: any = { STREAM_KEY: "k" };
const call = async (method: string, params: unknown) => {
  const res = await handleMcp(new Request("https://hub/mcp", {
    method: "POST", headers: { authorization: "Bearer k" }, body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }),
  }), env, hub);
  return (await res.json()) as any;
};

test("MCP: touch events never come back, whatever the filter says", async () => {
  expect(log.filter(r => r.event.kind === "touch")).toHaveLength(3);
  const cases: [any, number[]][] = [
    [{}, [2]],
    [{ kinds: ["touch"] }, []],
    [{ kinds: ["touch", "pr"] }, [2]],
    [{ actions: ["edited", "in_progress"] }, []],
    [{ touch: true }, [2]],   // not a parameter: ignored
  ];
  for (const [args, seqs] of cases) {
    for (const name of ["list_events", "wait_events"]) {
      const out = (await call("tools/call", { name, arguments: { since: 0, timeout_s: 0, ...args } })).result.structuredContent;
      expect(out.events.map((e: any) => e.seq)).toEqual(seqs);
      expect(out.events.filter((e: any) => e.kind === "touch")).toEqual([]);
    }
  }
});

test("MCP: the tool schema does not offer touch", async () => {
  const tools = (await call("tools/list", {})).result.tools;
  for (const t of tools) expect(t.inputSchema.properties.kinds.items.enum).not.toContain("touch");
  expect(tools[0].inputSchema.properties.kinds.items.enum).toContain("check");
});
