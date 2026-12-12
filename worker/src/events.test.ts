import { expect, test } from "bun:test";
import { createHmac } from "node:crypto";
import { Database } from "bun:sqlite";
import { ensureEpoch, GITHUB_EVENTS, helloFrame, isClassic, isPublic, KINDS, matches, selectEvents, summarize, verifyGithubSignature, visibleTo, wantsTouch, type TouchEvent } from "./events.ts";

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
  expect(summarize("pull_request", { action: "edited", repository, pull_request: pr })).toMatchObject({ kind: "touch", item: "pr", action: "edited", number: 7 }); // opt-in only, see touch tests
  expect(summarize("pull_request", { action: "bogus", repository, pull_request: pr })).toBeNull();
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
  expect(summarize("issue_comment", { action: "bogus", repository, issue: {}, comment: {} })).toBeNull();
  expect(summarize("pull_request_review_comment", { action: "created", repository, pull_request: { number: 3, title: "T" }, comment: { html_url: "rc", user, body: "nit", path: "a.ts" } }))
    .toMatchObject({ kind: "comment", on: "pr", number: 3, path: "a.ts", body: "nit" });
});

test("reviews, checks, pushes, pings", () => {
  expect(summarize("pull_request_review", { action: "submitted", repository, pull_request: { number: 3, title: "T" }, review: { state: "APPROVED", user, html_url: "r", body: null } }))
    .toMatchObject({ kind: "review", state: "approved", body: "" });
  expect(summarize("workflow_run", { action: "completed", repository, workflow_run: { name: "CI", conclusion: "failure", head_branch: "fix", head_sha: "abc", pull_requests: [{ number: 7 }], html_url: "w", event: "pull_request", actor: user } }))
    .toEqual({ kind: "check", action: "completed", repo: "acme/app", private: false, sender: "", source: "workflow_run", name: "CI", conclusion: "failure", branch: "fix", sha: "abc", prs: [7], url: "w", author: "alice", trigger: "pull_request" });
  expect(summarize("workflow_run", { action: "cancelled", repository, workflow_run: {} })).toBeNull();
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

// ---- touch ----

const touchOf = (event: string, payload: any) => summarize(event, { repository, sender, ...payload }) as TouchEvent | null;

test("touch: every listed action summarizes, the rest stay dropped", () => {
  const pr = { number: 7, updated_at: "2026-01-02T03:04:05Z" }, is = { number: 3, updated_at: "2026-02-02T00:00:00Z" };
  const table: [string, string[], any][] = [
    ["pull_request", ["edited", "assigned", "unassigned", "review_requested", "review_request_removed", "milestoned", "demilestoned", "auto_merge_enabled", "auto_merge_disabled", "locked", "unlocked"], { pull_request: pr }],
    ["issues", ["edited", "assigned", "unassigned", "milestoned", "demilestoned", "typed", "untyped", "pinned", "unpinned", "transferred", "deleted", "locked", "unlocked"], { issue: is }],
    ["issue_comment", ["edited", "deleted"], { issue: is, comment: { id: 11, updated_at: "2026-03-03T00:00:00Z" } }],
    ["pull_request_review_comment", ["edited", "deleted"], { pull_request: pr, comment: { id: 12 } }],
    ["pull_request_review", ["edited", "dismissed"], { pull_request: pr, review: { id: 13 } }],
    ["workflow_run", ["requested", "in_progress"], { workflow_run: { id: 99, run_attempt: 2, status: "in_progress", name: "CI", head_branch: "fix", head_sha: "abc", html_url: "https://github.com/acme/app/actions/runs/99", updated_at: "2026-04-04T00:00:00Z" } }],
  ];
  for (const [event, actions, extra] of table) {
    for (const action of actions) {
      expect(touchOf(event, { action, ...extra })).toMatchObject({ kind: "touch", action, repo: "acme/app", private: false, sender: "bob" });
    }
    expect(touchOf(event, { action: "something_new", ...extra })).toBeNull();
  }
  // lifecycle actions stay their own kinds
  expect(summarize("pull_request", { action: "opened", repository, pull_request: pr })?.kind).toBe("pr");
  expect(summarize("workflow_run", { action: "completed", repository, workflow_run: {} })?.kind).toBe("check");
  expect(summarize("issue_comment", { action: "created", repository, issue: is, comment: {} })?.kind).toBe("comment");
});

test("touch: item, ids and the time field", () => {
  expect(touchOf("pull_request", { action: "edited", pull_request: { number: 7, updated_at: "T1" } }))
    .toEqual({ kind: "touch", action: "edited", repo: "acme/app", private: false, sender: "bob", item: "pr", number: 7, updated_at: "T1" });
  expect(touchOf("issues", { action: "assigned", issue: { number: 3 } }))
    .toEqual({ kind: "touch", action: "assigned", repo: "acme/app", private: false, sender: "bob", item: "issue", number: 3 }); // no updated_at in the payload: no field
  expect(touchOf("issues", { action: "edited", issue: { number: 3, pull_request: {} } })).toBeNull(); // like the lifecycle kind: PRs come as pull_request
  expect(touchOf("issue_comment", { action: "edited", issue: { number: 4, pull_request: {} }, comment: { id: 5, updated_at: "C" } }))
    .toMatchObject({ item: "comment", on: "pr", number: 4, id: 5, updated_at: "C" });
  expect(touchOf("issue_comment", { action: "deleted", issue: { number: 4 }, comment: { id: 5 } })).toMatchObject({ item: "comment", on: "issue", id: 5 });
  expect(touchOf("pull_request_review", { action: "dismissed", pull_request: { number: 8 }, review: { id: 6, submitted_at: "R" } }))
    .toMatchObject({ item: "review", number: 8, id: 6, updated_at: "R" });
  expect(touchOf("workflow_run", { action: "requested", workflow_run: { id: 99, run_attempt: 1, status: "queued", name: "CI", head_sha: "abc", html_url: "u" } }))
    .toEqual({ kind: "touch", action: "requested", repo: "acme/app", private: false, sender: "bob", item: "run", id: 99, attempt: 1, status: "queued", name: "CI", branch: "", sha: "abc", url: "u" });
});

test("touch is not classic, follows keyless rules, and is opt-in per client", () => {
  const t = touchOf("pull_request", { action: "edited", pull_request: { number: 7 } })!;
  const ev = summarize("pull_request", { action: "opened", repository, pull_request: { number: 7 } })!;
  expect(isClassic(t)).toBe(false);
  // default clients (with or without `all`), keyed or keyless, and sockets from before the field existed: never
  for (const a of [{ access: "key" as const }, { access: "key" as const, all: true }, { access: "public" as const, all: true }, {}])
    expect(visibleTo(a, t)).toBe(false);
  expect(visibleTo({ access: "key", all: true, touch: true }, t)).toBe(true);
  expect(visibleTo({ access: "key", touch: true }, t)).toBe(true);
  expect(visibleTo({ access: "public", touch: true }, t)).toBe(true);
  expect(visibleTo({ access: "public", touch: true }, { ...t, private: true })).toBe(false); // keyless: public repos only
  // the flag does not change the rules for other kinds
  expect(visibleTo({ access: "key", touch: true }, ev)).toBe(true); // classic
  expect(visibleTo({ access: "key", touch: true }, summarize("push", { repository, ref: "refs/heads/main", after: "a" })!)).toBe(false); // not classic, no `all`
  expect(visibleTo({ access: "key", all: true }, ev)).toBe(true);
});

test("touch: first-frame opt-in, by flag or by kinds", () => {
  expect(wantsTouch({})).toBe(false);
  expect(wantsTouch({ touch: true })).toBe(true);
  expect(wantsTouch({ touch: "true" })).toBe(false);
  expect(wantsTouch({ touch: false, kinds: ["pr"] })).toBe(false);
  expect(wantsTouch({ kinds: ["pr", "touch"] })).toBe(true);
  expect(wantsTouch({ kinds: "touch" })).toBe(false);
});

test("touch never matches the default filter or an explicit kind unless the filter says touch: true", () => {
  const t = touchOf("pull_request", { action: "edited", pull_request: { number: 7 } })!;
  expect(matches({}, t)).toBe(false);
  expect(matches({ kinds: ["touch"] }, t)).toBe(false);   // what an MCP caller could ask for
  expect(matches({ repos: ["acme/*"], actions: ["edited"] }, t)).toBe(false);
  expect(matches({ touch: true }, t)).toBe(true);
  expect(matches({ touch: true, kinds: ["pr"] }, t)).toBe(false);
  expect(matches({ touch: true, kinds: ["touch"] }, t)).toBe(true);
  expect(KINDS).not.toContain("touch");
});

test("selectEvents (hub query and wait, so MCP): touch is skipped, the cursor passes it", () => {
  const t = touchOf("pull_request", { action: "edited", pull_request: { number: 7 } })!;
  const pr = summarize("pull_request", { action: "opened", repository, pull_request: { number: 7 } })!;
  const rows = [{ seq: 1, event: t }, { seq: 2, event: pr }, { seq: 3, event: t }];
  expect(selectEvents(rows, 0, {}, 10, "key")).toEqual({ events: [{ seq: 2, event: pr }], next_since: 3 });
  expect(selectEvents(rows, 0, { kinds: ["touch"] }, 10, "key")).toEqual({ events: [], next_since: 3 });
  expect(selectEvents(rows, 0, { touch: true }, 10, "key").events.map(r => r.seq)).toEqual([1, 2, 3]);
  expect(selectEvents(rows, 0, { touch: true }, 1, "key")).toEqual({ events: [{ seq: 1, event: t }], next_since: 1 });
  expect(selectEvents(rows, 0, {}, 10, "public").events).toEqual([{ seq: 2, event: pr }]);
});

test("touch needs no new GitHub subscription", () => {
  expect(GITHUB_EVENTS).toEqual(["pull_request", "issues", "issue_comment", "pull_request_review", "pull_request_review_comment", "check_suite", "workflow_run", "push"]);
});

// ---- hello epoch ----

/** A real SQLite database behind the same call shape as Durable Object `sql.exec`. */
const sqlOf = (db: Database) => (q: string, ...b: unknown[]) => { const rows = db.prepare(q).all(...(b as any[])) as any[]; return { toArray: () => rows }; }; // runs at once, like exec()

test("hello: the existing fields are kept, epoch is added", () => {
  expect(JSON.parse(helloFrame(57, 1, false, "abc", "0.4.1", 1))).toEqual({ type: "hello", last: 57, first: 1, more: false, version: "0.4.1", protocol: 1, epoch: "abc" });
  expect(Object.keys(JSON.parse(helloFrame(0, 0, true, "e", "0.4.1", 1)))).toEqual(["type", "last", "first", "more", "version", "protocol", "epoch"]);
});

test("epoch: stable for the same storage, new after a reset", () => {
  const db = new Database(":memory:");
  const sql = sqlOf(db);
  const e1 = ensureEpoch(sql);
  expect(e1).toMatch(/^[0-9a-f]{24}$/);
  expect(ensureEpoch(sql)).toBe(e1);             // the Durable Object woke up again (reconnect, hibernation)
  expect(ensureEpoch(sql)).toBe(e1);
  db.query("DROP TABLE meta").run();              // a reset: storage wiped
  const e2 = ensureEpoch(sql);
  expect(e2).not.toBe(e1);
  expect(ensureEpoch(sqlOf(new Database(":memory:")))).not.toBe(e1); // a fresh deployment
  expect(ensureEpoch(sql)).toBe(e2);
});
