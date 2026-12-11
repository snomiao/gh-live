import { expect, test } from "bun:test";
import { baseUrl, configPath, deliveryHint, envVar, deployHint, isHostname, isWorkerName, parseAccounts, parseDeployUrl, parseResource, parseTarget, sameHookUrl, wranglerToml } from "./lib.ts";

test("baseUrl normalizes what people paste", () => {
  expect(baseUrl("hooks.example.com")).toBe("https://hooks.example.com");
  expect(baseUrl("https://hooks.example.com/")).toBe("https://hooks.example.com");
  expect(baseUrl("wss://hooks.example.com/github/stream")).toBe("https://hooks.example.com");
  expect(baseUrl("https://hooks.example.com/mcp")).toBe("https://hooks.example.com");
  expect(baseUrl("https://hooks.example.com/github")).toBe("https://hooks.example.com");
  expect(baseUrl("localhost:8787")).toBe("http://localhost:8787");
  expect(baseUrl("ws://localhost:8787/github/stream")).toBe("http://localhost:8787");
});

test("config path follows GH_LIVE_CONFIG (or the old GHWH_CONFIG), then XDG_CONFIG_HOME", () => {
  const none = () => false;
  expect(configPath({ GH_LIVE_CONFIG: "/x/c.json", GHWH_CONFIG: "/y/c.json" }, none)).toBe("/x/c.json");
  expect(configPath({ GHWH_CONFIG: "/y/c.json" }, none)).toBe("/y/c.json");
  expect(configPath({ XDG_CONFIG_HOME: "/xdg" }, none)).toBe("/xdg/gh-live/config.json");
  expect(configPath({ XDG_CONFIG_HOME: "relative" }, none)).toEndWith("/.config/gh-live/config.json");
});

test("an existing ghwh/config.json is used until there is a gh-live one", () => {
  const only = (...ps: string[]) => (p: string) => ps.includes(p);
  expect(configPath({ XDG_CONFIG_HOME: "/xdg" }, only("/xdg/ghwh/config.json"))).toBe("/xdg/ghwh/config.json");
  expect(configPath({ XDG_CONFIG_HOME: "/xdg" }, only("/xdg/ghwh/config.json", "/xdg/gh-live/config.json"))).toBe("/xdg/gh-live/config.json");
});

test("env vars: GH_LIVE_* first, then GHWH_*; empty counts as unset", () => {
  expect(envVar("KEY", { GH_LIVE_KEY: "a", GHWH_KEY: "b" })).toBe("a");
  expect(envVar("KEY", { GH_LIVE_KEY: " ", GHWH_KEY: "b" })).toBe("b");
  expect(envVar("KEY", {})).toBeUndefined();
});

test("targets, names, hostnames", () => {
  expect(parseTarget("acme/app")).toEqual({ target: "acme/app", type: "repo" });
  expect(parseTarget("https://github.com/acme/app/")).toEqual({ target: "acme/app", type: "repo" });
  expect(parseTarget("acme")).toEqual({ target: "acme", type: "org" });
  expect(parseTarget("a/b/c")).toBeNull();
  expect(isWorkerName("ghwh")).toBe(true);
  expect(isWorkerName("My_Hub")).toBe(false);
  expect(isHostname("hooks.example.com")).toBe(true);
  expect(isHostname("https://hooks.example.com")).toBe(false);
  expect(isHostname("localhost")).toBe(false);
});

test("wrangler output parsing", () => {
  const whoami = [
    "┌──────────────┬──────────────────────────────────┐",
    "│ Account Name │ Account ID                       │",
    "├──────────────┼──────────────────────────────────┤",
    "│ Acme         │ 0123456789abcdef0123456789abcdef │",
    "│ Side project │ fedcba9876543210fedcba9876543210 │",
    "└──────────────┴──────────────────────────────────┘",
  ].join("\n");
  expect(parseAccounts(whoami)).toEqual([
    { id: "0123456789abcdef0123456789abcdef", name: "Acme" },
    { id: "fedcba9876543210fedcba9876543210", name: "Side project" },
  ]);
  expect(parseDeployUrl("Deployed ghwh triggers\n  https://ghwh.acme.workers.dev\n")).toBe("https://ghwh.acme.workers.dev");
  expect(parseDeployUrl("Deployed\n  hooks.example.com (custom domain)")).toBeNull();
  expect(deployHint("You need to register a workers.dev subdomain before publishing")).toContain("workers.dev subdomain");
  expect(deployHint("all good")).toBeNull();
});

test("wrangler.toml for a deployment", () => {
  const toml = wranglerToml({ name: "hub", domain: "hooks.example.com", accountId: "0123456789abcdef0123456789abcdef", publicEvents: true });
  expect(toml).toContain('name = "hub"');
  expect(toml).toContain('routes = [{ pattern = "hooks.example.com", custom_domain = true }]');
  expect(toml).toContain('account_id = "0123456789abcdef0123456789abcdef"');
  expect(toml).toContain('PUBLIC_EVENTS = "true"');
  expect(toml).toContain('class_name = "Hub"');
  expect(wranglerToml({ name: "hub", publicEvents: false })).not.toContain("routes");
});

test("delivery hints", () => {
  expect(deliveryHint({ status: "Invalid HTTP Response: 401", code: 401 })).toContain("secret");
  expect(deliveryHint({ status: "failed to connect to host", code: 0 })).toContain("couldn't connect");
});

test("sameHookUrl ignores trailing slashes and host case", () => {
  const url = "https://hooks.example.com/github";
  expect(sameHookUrl("https://hooks.example.com/github/", url)).toBe(true);
  expect(sameHookUrl("https://Hooks.Example.COM/github//", url)).toBe(true);
  expect(sameHookUrl(url, url)).toBe(true);
  expect(sameHookUrl("https://hooks.example.com/github/stream", url)).toBe(false);
  expect(sameHookUrl("https://other.example.com/github", url)).toBe(false);
  expect(sameHookUrl("http://hooks.example.com/github", url)).toBe(false);
  expect(sameHookUrl("https://hooks.example.com/GitHub", url)).toBe(false); // paths stay case-sensitive
  expect(sameHookUrl(undefined, url)).toBe(false);
});

test("parseResource: what each pasted URL stands for", () => {
  const acct = "0123456789abcdef0123456789abcdef";
  expect(parseResource("https://github.com/snomiao")).toEqual({ type: "owner", owner: "snomiao" });
  expect(parseResource("github.com/snomiao/")).toEqual({ type: "owner", owner: "snomiao" });
  expect(parseResource("https://github.com/orgs/acme/repositories")).toEqual({ type: "owner", owner: "acme" });
  expect(parseResource("snomiao")).toEqual({ type: "owner", owner: "snomiao" });
  expect(parseResource("https://github.com/snomiao/gh-live/pulls?q=is%3Aopen")).toEqual({ type: "repo", target: "snomiao/gh-live" });
  expect(parseResource("https://github.com/snomiao/gh-live.git")).toEqual({ type: "repo", target: "snomiao/gh-live" });
  expect(parseResource("snomiao/gh-live")).toEqual({ type: "repo", target: "snomiao/gh-live" });
  expect(parseResource("https://github.com/apps/gh-live-acme")).toEqual({ type: "app", slug: "gh-live-acme" });
  expect(parseResource("https://github.com/settings/apps/gh-live-me")).toEqual({ type: "app", slug: "gh-live-me" });
  expect(parseResource("https://github.com/organizations/acme/settings/apps/gh-live-acme/permissions")).toEqual({ type: "app", slug: "gh-live-acme" });
  expect(parseResource(`https://dash.cloudflare.com/${acct}`)).toEqual({ type: "cloudflare", accountId: acct });
  expect(parseResource(`https://dash.cloudflare.com/${acct}/workers/services/view/gh-live/production`)).toEqual({ type: "cloudflare", accountId: acct, worker: "gh-live" });
  expect(parseResource("https://dash.cloudflare.com/login")).toBeNull();
  expect(parseResource("hooks.example.com")).toEqual({ type: "host", url: "https://hooks.example.com" });
  expect(parseResource("hooks.example.com/mcp")).toEqual({ type: "host", url: "https://hooks.example.com" });
  expect(parseResource("https://hooks.example.com/github")).toEqual({ type: "host", url: "https://hooks.example.com" });
  expect(parseResource("https://github.com/settings/profile")).toBeNull();
  expect(parseResource("not a url")).toBeNull();
});

test("wrangler.toml retries app deliveries on a cron", () => {
  expect(wranglerToml({ name: "hub", publicEvents: false })).toContain('crons = ["*/5 * * * *"]');
});
