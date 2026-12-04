import { expect, test } from "bun:test";
import { baseUrl, configPath, deliveryHint, deployHint, isHostname, isWorkerName, parseAccounts, parseDeployUrl, parseTarget, sameHookUrl, wranglerToml } from "./lib.ts";

test("baseUrl normalizes what people paste", () => {
  expect(baseUrl("hooks.example.com")).toBe("https://hooks.example.com");
  expect(baseUrl("https://hooks.example.com/")).toBe("https://hooks.example.com");
  expect(baseUrl("wss://hooks.example.com/github/stream")).toBe("https://hooks.example.com");
  expect(baseUrl("https://hooks.example.com/mcp")).toBe("https://hooks.example.com");
  expect(baseUrl("https://hooks.example.com/github")).toBe("https://hooks.example.com");
  expect(baseUrl("localhost:8787")).toBe("http://localhost:8787");
  expect(baseUrl("ws://localhost:8787/github/stream")).toBe("http://localhost:8787");
});

test("config path follows GHWH_CONFIG, then XDG_CONFIG_HOME", () => {
  expect(configPath({ GHWH_CONFIG: "/x/c.json" })).toBe("/x/c.json");
  expect(configPath({ XDG_CONFIG_HOME: "/xdg" })).toBe("/xdg/ghwh/config.json");
  expect(configPath({ XDG_CONFIG_HOME: "relative" })).toEndWith("/.config/ghwh/config.json");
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
