import { expect, test } from "bun:test";
import { createVerify, generateKeyPairSync } from "node:crypto";
import { appJwt, appName, manifest, newAppUrl, pemToPkcs8, PERMISSIONS, toRedeliver, type Delivery } from "./app.ts";
import { GITHUB_EVENTS } from "./events.ts";

test("a PKCS#1 key from GitHub signs JWTs that verify, with the app id as issuer", async () => {
  const { privateKey, publicKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
  const pkcs1 = privateKey.export({ type: "pkcs1", format: "pem" }).toString();
  const pkcs8 = privateKey.export({ type: "pkcs8", format: "pem" }).toString();
  expect(pemToPkcs8(pkcs1)).toBe(pemToPkcs8(pkcs8)); // wrapping PKCS#1 gives exactly the PKCS#8 encoding
  const now = Date.UTC(2026, 11, 11);
  const jwt = await appJwt({ id: 123, key: pemToPkcs8(pkcs1) }, now);
  const [h, p, s] = jwt.split(".");
  const v = createVerify("RSA-SHA256");
  v.update(`${h}.${p}`);
  expect(v.verify(publicKey, Buffer.from(s, "base64url"))).toBe(true);
  const claims = JSON.parse(Buffer.from(p, "base64url").toString());
  expect(claims).toEqual({ iat: now / 1000 - 60, exp: now / 1000 + 540, iss: "123" });
});

const d = (id: number, guid: string, code: number, minutesAgo: number, now: number): Delivery =>
  ({ id, guid, status_code: code, delivered_at: new Date(now - minutesAgo * 60_000).toISOString(), event: "push" });

test("redeliver: the newest attempt of each delivery that never succeeded, within 3 days, at most 3 tries", () => {
  const now = Date.UTC(2026, 11, 11);
  const list = [
    d(1, "ok", 202, 5, now),
    d(2, "failed", 502, 10, now), d(3, "failed", 0, 4, now),     // retried once already, still failing: retry newest (3)
    d(4, "fixed", 401, 30, now), d(5, "fixed", 202, 20, now),     // a later attempt worked
    d(6, "old", 500, 4 * 24 * 60, now),                           // past GitHub's window
    d(7, "tired", 500, 1, now),
    { ...d(8, "creation-ping", 401, 2, now), event: "ping" },     // GitHub doesn't redeliver pings
  ];
  expect(toRedeliver(list, { tired: 3 }, now).map(x => x.id)).toEqual([3]);
  expect(toRedeliver(list, {}, now).map(x => x.id)).toEqual([7, 3]);
});

test("manifest: hub webhook, read-only permissions, every streamed event, private", () => {
  const m = manifest("https://hooks.example.com", "acme");
  expect(m.hook_attributes).toEqual({ url: "https://hooks.example.com/github", active: true });
  expect(m.redirect_url).toBe("https://hooks.example.com/app/callback");
  expect(m.public).toBe(false);
  expect(m.default_events).toEqual(GITHUB_EVENTS);
  expect(Object.values(PERMISSIONS).every(v => v === "read")).toBe(true);
  expect(appName("a-very-long-organization-name-indeed")).toHaveLength(34);
  expect(newAppUrl("acme", "org", "s1")).toBe("https://github.com/organizations/acme/settings/apps/new?state=s1");
  expect(newAppUrl("me", "user", "s1")).toBe("https://github.com/settings/apps/new?state=s1");
});
