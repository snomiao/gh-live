// Shared by index.ts and mcp.ts. (The Worker entry module may only export handlers and classes.)
import type { HookEvent } from "./events.ts";
import type { Hub } from "./index.ts";

export const VERSION = "0.4.1"; // stamped from cli/Cargo.toml by scripts/build-npm.ts
/**
 * The stream protocol (docs/protocol.md), one number raised whenever behaviour on the wire changes; the CLI has
 * the same. The hub serves older clients, so it is upgraded first.
 */
export const PROTOCOL = 1;
/** Sent with the WebSocket's 101 response, so a client knows the hub's version before any frame. */
export const versionHeaders = (): Record<string, string> => ({ "x-gh-live-version": VERSION, "x-gh-live-protocol": String(PROTOCOL) });
export type Env = { GITHUB_WEBHOOK_SECRET: string; STREAM_KEY: string; PUBLIC_EVENTS?: string; HUB: DurableObjectNamespace<Hub> };
/** "key": every event; "public": only events from repos GitHub marked public. */
export type Access = "key" | "public";
export type Row = { seq: number; event: HookEvent };
export const publicEnabled = (env: Pick<Env, "PUBLIC_EVENTS">) => /^(1|true|yes|on)$/i.test(env.PUBLIC_EVENTS ?? "");
