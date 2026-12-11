import { expect, test } from "bun:test";
import { createHmac } from "node:crypto";
import { isClassic, isPublic, matches, summarize, verifyGithubSignature } from "./events.ts";

const body = new TextEncoder().encode(JSON.stringify({ zen: "hi" }));
const sign = (secret: string) => "sha256=" + createHmac("sha256", secret).update(body).digest("hex");

test("signature: only the exact body under the secret passes", async () => {
  expect(await verifyGithubSignature("s3cret", sign("s3cret"), body)).toBe(true);
  expect(await verifyGithubSignature("s3cret", sign("other"), body)).toBe(false);
  expect(await verifyGithubSignature("s3cret", sign("s3cret"), new TextEncoder().encode("{}"))).toBe(false);
  expect(await verifyGithubSignature("s3cret", null, body)).toBe(false);
  expect(await verifyGithubSignature("", sign(""), body)).toBe(false);
});

const repository = { full_name: "acme/app", private: false, default_branch: "main" };
const user = { login: "alice" };
const sender = { login: "bob" };

test("pull_request: lifecycle, synchronize and labels; other actions dropped", () => {
  const pr = { number: 7, title: "Fix", html_url: "https://github.com/acme/app/pull/7", user, draft: false, merged: true, base: { ref: "main" }, head: { label: "alice:fix", sha: "abc" } };
  expect(summarize("pull_request", { action: "closed", repository, sender, pull_request: pr })).toEqual({
    kind: "pr", action: "closed", repo: "acme/app", private: false, sender: "bob", number: 7, title: "Fix", url: pr.html_url,
    author: "alice", draft: false, merged: true, base: "main", head: "alice:fix", sha: "abc",
  });
  expect(summarize("pull_request", { action: "labeled", repository, pull_request: pr, label: { name: "bug" } })).toMatchObject({ action: "labeled", label: "bug" });
  expect(summarize("pull_request", { action: "synchronize", repository, pull_request: pr })?.action).toBe("synchronize");
  expect(summarize("pull_request", { action: "edited", repository, pull_request: pr })).toBeNull();
});

test("private unless GitHub says public", () => {
  expect(summarize("issues", { action: "opened", repository: { full_name: "a/b", private: true }, issue: { number: 1 } })?.private).toBe(true);
  expect(summarize("issues", { action: "opened", repository: { full_name: "a/b" }, issue: { number: 1 } })?.private).toBe(true);
  expect(summarize("ping", { hook_id: 9, organization: { login: "acme" } })).toMatchObject({ kind: "ping", repo: "acme/*", private: true });
});

test("issues skip PRs; comments say where they are", () => {
  expect(summarize("issues", { action: "opened", repository, issue: { number: 1, pull_request: {} } })).toBeNull();
  expect(summarize("issues", { action: "opened", repository, issue: { number: 1, title: "Bug", html_url: "u", user } })?.kind).toBe("issue");
  const c = summarize("issue_comment", { action: "created", repository, issue: { number: 2, title: "T", pull_request: {} }, comment: { html_url: "c", user, body: "x".repeat(5000) } });
  expect(c).toMatchObject({ kind: "comment", on: "pr", number: 2, url: "c", author: "alice" });
  expect((c as any).body.length).toBe(1000);
  expect(summarize("issue_comment", { action: "edited", repository, issue: {}, comment: {} })).toBeNull();
  expect(summarize("pull_request_review_comment", { action: "created", repository, pull_request: { number: 3, title: "T" }, comment: { html_url: "rc", user, body: "nit", path: "a.ts" } }))
    .toMatchObject({ kind: "comment", on: "pr", number: 3, path: "a.ts", body: "nit" });
});

test("reviews, checks, pushes, pings", () => {
  expect(summarize("pull_request_review", { action: "submitted", repository, pull_request: { number: 3, title: "T" }, review: { state: "APPROVED", user, html_url: "r", body: null } }))
    .toMatchObject({ kind: "review", state: "approved", body: "" });
  expect(summarize("workflow_run", { action: "completed", repository, workflow_run: { name: "CI", conclusion: "failure", head_branch: "fix", head_sha: "abc", pull_requests: [{ number: 7 }], html_url: "w", event: "pull_request", actor: user } }))
    .toEqual({ kind: "check", action: "completed", repo: "acme/app", private: false, sender: "", source: "workflow_run", name: "CI", conclusion: "failure", branch: "fix", sha: "abc", prs: [7], url: "w", author: "alice", trigger: "pull_request" });
  expect(summarize("workflow_run", { action: "requested", repository, workflow_run: {} })).toBeNull();
  expect(summarize("check_suite", { action: "completed", repository, check_suite: { app: { name: "GitHub Actions" }, conclusion: "success", head_branch: "main", head_sha: "abc", pull_requests: [] } }))
    .toMatchObject({ kind: "check", source: "check_suite", name: "GitHub Actions", url: "https://github.com/acme/app/commit/abc/checks", prs: [] });
  const push = { repository, ref: "refs/heads/main", after: "new", before: "old", commits: [{}, {}], head_commit: { message: "Fix it\n\nbody" }, forced: false, compare: "cmp", pusher: { name: "alice" } };
  expect(summarize("push", push)).toMatchObject({ kind: "push", action: "pushed", branch: "main", sha: "new", commits: 2, message: "Fix it", url: "cmp", author: "alice" });
  expect(summarize("push", { ...push, ref: "refs/heads/feature" })).toBeNull();
  expect(summarize("push", { ...push, deleted: true })).toBeNull();
  expect(summarize("ping", { hook_id: 9, repository })).toEqual({ kind: "ping", action: "ping", repo: "acme/app", private: false, sender: "", hookId: 9 });
});

test("classic clients only see what the first hub kept", () => {
  const pr = (action: string) => summarize("pull_request", { action, repository, pull_request: {} })!;
  expect(isClassic(pr("opened"))).toBe(true);
  expect(isClassic(pr("synchronize"))).toBe(false);
  expect(isClassic(summarize("ping", { hook_id: 1, repository })!)).toBe(true);
  expect(isClassic(summarize("issue_comment", { action: "created", repository, issue: {}, comment: {} })!)).toBe(false);
  expect(isPublic(pr("opened"))).toBe(true);
  expect(isPublic({ kind: "pr", repo: "old/event" } as any)).toBe(false); // stored before `private` existed
});

test("filter", () => {
  const ev = summarize("issues", { action: "opened", repository, issue: { number: 1, title: "Bug", user } })!;
  const ping = summarize("ping", { hook_id: 1, repository })!;
  expect(matches({}, ev)).toBe(true);
  expect(matches({}, ping)).toBe(false);
  expect(matches({ kinds: ["ping"] }, ping)).toBe(true);
  expect(matches({ repos: ["ACME/*"] }, ev)).toBe(true);
  expect(matches({ repos: ["acme/other", "acme/app"] }, ev)).toBe(true);
  expect(matches({ repos: ["acm/*"] }, ev)).toBe(false);
  expect(matches({ actions: ["closed"] }, ev)).toBe(false);
});

test("installation: the account as owner/*, the repos it's about, never public", () => {
  const installation = { id: 55, app_slug: "gh-live-acme", account: { login: "acme" }, repository_selection: "all" };
  const created = summarize("installation", { action: "created", installation, sender, repositories: [{ full_name: "acme/a" }, { full_name: "acme/b" }] });
  expect(created).toEqual({
    kind: "install", action: "created", repo: "acme/*", private: true, sender: "bob", app: "gh-live-acme", installation: 55,
    selection: "all", repos: ["acme/a", "acme/b"], count: 2,
  });
  expect(isClassic(created!)).toBe(false);
  expect(matches({ repos: ["acme/*"], kinds: ["install"] }, created!)).toBe(true);
  const removed = summarize("installation_repositories", {
    action: "removed", installation: { ...installation, repository_selection: undefined }, repository_selection: "selected",
    repositories_added: [], repositories_removed: [{ full_name: "acme/old" }],
  });
  expect(removed).toMatchObject({ action: "removed", selection: "selected", repos: ["acme/old"], count: 1 });
  const many = Array.from({ length: 150 }, (_, i) => ({ full_name: `acme/r${i}` }));
  expect(summarize("installation", { action: "created", installation, repositories: many })).toMatchObject({ count: 150 });
  expect((summarize("installation", { action: "created", installation, repositories: many }) as any).repos).toHaveLength(100);
  expect(summarize("installation", { action: "created", installation: {} })).toBeNull();
  expect(summarize("installation", { action: "bogus", installation })).toBeNull();
});
