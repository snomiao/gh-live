// GitHub webhook checks, the small event summary the hub stores and streams, and the filters shared
// by /github/stream and /mcp. No Worker APIs here, so `bun test` covers it directly.

/** True when `X-Hub-Signature-256` is the HMAC-SHA256 of the exact body under `secret`. */
export async function verifyGithubSignature(secret: string, header: string | null, body: ArrayBuffer | Uint8Array): Promise<boolean> {
  if (!secret || !header?.startsWith("sha256=")) return false;
  const key = await crypto.subtle.importKey("raw", new TextEncoder().encode(secret), { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  const mac = new Uint8Array(await crypto.subtle.sign("HMAC", key, body as BufferSource));
  const want = [...mac].map(b => b.toString(16).padStart(2, "0")).join("");
  const got = header.slice("sha256=".length).toLowerCase();
  if (got.length !== want.length) return false;
  let diff = 0;
  for (let i = 0; i < want.length; i++) diff |= want.charCodeAt(i) ^ got.charCodeAt(i);
  return diff === 0;
}

/**
 * Every event: `kind`, `action`, `repo` (owner/name, or owner/* for an org hook's ping), `private`
 * (false only when GitHub said the repo is public; keyless clients see only those) and `sender`
 * (the login whose action triggered it).
 */
type Common = { repo: string; private: boolean; sender: string };
type Item = Common & { number: number; title: string; url: string; author: string };
export type PrEvent = Item & {
  kind: "pr";
  action: "opened" | "reopened" | "ready_for_review" | "converted_to_draft" | "closed" | "synchronize" | "labeled" | "unlabeled";
  draft: boolean;
  merged: boolean;
  base: string;          // base branch
  head: string;          // head label, owner:branch
  sha: string;           // head commit
  label?: string;        // labeled / unlabeled
};
export type IssueEvent = Item & { kind: "issue"; action: "opened" | "reopened" | "closed" | "labeled" | "unlabeled"; reason: string; label?: string };
/** A new comment: on an issue, a PR conversation, or (with `path`) inline in a PR review. `url` is the comment. */
export type CommentEvent = Item & { kind: "comment"; action: "created"; on: "issue" | "pr"; body: string; path?: string };
/** A submitted PR review. `state`: approved / changes_requested / commented. `url` is the review. */
export type ReviewEvent = Item & { kind: "review"; action: "submitted"; state: string; body: string };
/** A finished check suite or workflow run. `prs` are the PR numbers GitHub links it to (none for forks). */
export type CheckEvent = Common & {
  kind: "check"; action: "completed"; source: "check_suite" | "workflow_run";
  name: string; conclusion: string; branch: string; sha: string; prs: number[]; url: string; author: string;
  trigger?: string;      // workflow_run: what started it (push, pull_request, schedule…)
};
/** A push to the default branch (other branches are dropped). `url` compares before…after. */
export type PushEvent = Common & {
  kind: "push"; action: "pushed"; branch: string; sha: string; before: string; commits: number;
  message: string;       // head commit's first line
  forced: boolean; url: string; author: string;
};
export type PingEvent = Common & { kind: "ping"; action: "ping"; hookId: number };
/**
 * A GitHub App installation changed. `repo` is owner/* (the account it's installed on). Actions: created, deleted,
 * suspend, unsuspend, new_permissions_accepted (GitHub's `installation`), added, removed (`installation_repositories`).
 * `repos` are the repos the action is about, cut at 100; `count` is how many there were.
 * `selection`: "all" (every repo, including future ones) or "selected".
 */
export type InstallEvent = Common & {
  kind: "install"; action: "created" | "deleted" | "suspend" | "unsuspend" | "new_permissions_accepted" | "added" | "removed";
  app: string; installation: number; selection: string; repos: string[]; count: number;
};
/**
 * "Something about this item changed" (an edit, an assignee, a milestone, a run starting…). Not a lifecycle event:
 * it only exists so a client that mirrors GitHub state (`gh-live` compat commands) knows to refetch. It is opt-in:
 * a stream client gets it only with `"touch": true` (or `"touch"` in its first frame's `kinds`), and `matches()` never
 * lets it through unless the filter says `touch: true`, so tail, watch, wait and MCP never see it.
 * `item` says what changed. `number` is the PR or issue (for a comment or review, the one it is on), `id` the comment,
 * review or run. `updated_at` is the item's own `updated_at` when the payload has one. Runs add `attempt`, `status`,
 * `name`, `branch`, `sha` and `url`; comments add `on`.
 */
export type TouchEvent = Common & {
  kind: "touch"; item: "pr" | "issue" | "run" | "comment" | "review"; action: string;
  number?: number; id?: number; attempt?: number; status?: string; updated_at?: string;
  on?: "issue" | "pr"; name?: string; branch?: string; sha?: string; url?: string;
};
export type HookEvent = PrEvent | IssueEvent | CommentEvent | ReviewEvent | CheckEvent | PushEvent | PingEvent | InstallEvent | TouchEvent;
export type Kind = HookEvent["kind"];
/** The kinds a client can ask for by default. `touch` is not in the list: it is opt-in (see TouchEvent). */
export const KINDS: Exclude<Kind, "touch">[] = ["pr", "issue", "comment", "review", "check", "push", "ping", "install"];

/** The GitHub events a webhook should send for every kind above. */
export const GITHUB_EVENTS = ["pull_request", "issues", "issue_comment", "pull_request_review", "pull_request_review_comment", "check_suite", "workflow_run", "push"];

const INSTALL_ACTIONS = new Set(["created", "deleted", "suspend", "unsuspend", "new_permissions_accepted", "added", "removed"]);
const PR_ACTIONS = new Set(["opened", "reopened", "ready_for_review", "converted_to_draft", "closed", "synchronize", "labeled", "unlabeled"]);
const ISSUE_ACTIONS = new Set(["opened", "reopened", "closed", "labeled", "unlabeled"]);
/** `touch` actions per GitHub event (the ones summarize() drops from the lifecycle kinds). */
const TOUCH_ACTIONS: Record<string, Set<string>> = {
  pull_request: new Set(["edited", "assigned", "unassigned", "review_requested", "review_request_removed", "milestoned", "demilestoned", "auto_merge_enabled", "auto_merge_disabled", "locked", "unlocked"]),
  issues: new Set(["edited", "assigned", "unassigned", "milestoned", "demilestoned", "typed", "untyped", "pinned", "unpinned", "transferred", "deleted", "locked", "unlocked"]),
  issue_comment: new Set(["edited", "deleted"]),
  pull_request_review_comment: new Set(["edited", "deleted"]),
  pull_request_review: new Set(["edited", "dismissed"]),
  workflow_run: new Set(["requested", "in_progress"]),
};
const TITLE = 300, BODY = 1000;
const str = (v: unknown, max = TITLE) => String(v ?? "").slice(0, max);
const firstLine = (v: unknown) => str(String(v ?? "").split("\n")[0]);
const at = (...times: unknown[]) => { const t = times.find(x => typeof x === "string" && x); return t ? { updated_at: String(t) } : {}; };
const maybe = <K extends string>(k: K, v: unknown) => (typeof v === "number" && Number.isFinite(v) ? ({ [k]: v } as Record<K, number>) : {});

/** The `touch` summary for an event whose lifecycle summary was dropped, or null when the action is not a touch. */
function touch(event: string, payload: any, common: Common): TouchEvent | null {
  const action = payload?.action;
  if (typeof action !== "string" || !TOUCH_ACTIONS[event]?.has(action)) return null;
  const base = { kind: "touch" as const, action, ...common };
  switch (event) {
    case "pull_request": {
      const pr = payload.pull_request ?? {};
      return { ...base, item: "pr", number: Number(pr.number), ...at(pr.updated_at) };
    }
    case "issues": {
      const is = payload.issue ?? {};
      if (is.pull_request) return null;
      return { ...base, item: "issue", number: Number(is.number), ...at(is.updated_at) };
    }
    case "issue_comment": {
      const is = payload.issue ?? {}, c = payload.comment ?? {};
      return { ...base, item: "comment", on: is.pull_request ? "pr" : "issue", number: Number(is.number), ...maybe("id", c.id), ...at(c.updated_at, is.updated_at) };
    }
    case "pull_request_review_comment": {
      const pr = payload.pull_request ?? {}, c = payload.comment ?? {};
      return { ...base, item: "comment", on: "pr", number: Number(pr.number), ...maybe("id", c.id), ...at(c.updated_at, pr.updated_at) };
    }
    case "pull_request_review": {
      const pr = payload.pull_request ?? {}, rv = payload.review ?? {};
      return { ...base, item: "review", number: Number(pr.number), ...maybe("id", rv.id), ...at(pr.updated_at, rv.submitted_at) };
    }
    case "workflow_run": {
      const wr = payload.workflow_run ?? {};
      return {
        ...base, item: "run", ...maybe("id", wr.id), ...maybe("attempt", wr.run_attempt), status: str(wr.status), name: str(wr.name),
        branch: str(wr.head_branch), sha: str(wr.head_sha), url: str(wr.html_url), ...at(wr.updated_at),
      };
    }
  }
  return null;
}

/** The fields consumers need, or null for events nobody watches. Edits and the like come back as `touch` (opt-in). */
export function summarize(event: string | null, payload: any): HookEvent | null {
  if (event === "installation" || event === "installation_repositories") return installation(event, payload);
  const r = payload?.repository;
  const repo = r?.full_name ?? (payload?.organization?.login ? `${payload.organization.login}/*` : undefined);
  if (typeof repo !== "string") return null;
  const common: Common = { repo, private: r?.private !== false, sender: str(payload.sender?.login) };
  const label = payload.label?.name !== undefined ? { label: str(payload.label.name) } : {};
  switch (event) {
    case "ping":
      return { kind: "ping", action: "ping", ...common, hookId: Number(payload.hook_id) || 0 };
    case "issues": {
      const is = payload.issue ?? {};
      if (!ISSUE_ACTIONS.has(payload.action) || is.pull_request) return touch(event, payload, common);
      return {
        kind: "issue", action: payload.action, ...common, number: Number(is.number), title: str(is.title),
        url: str(is.html_url), author: str(is.user?.login), reason: str(is.state_reason), ...label,
      };
    }
    case "issue_comment": {
      const is = payload.issue ?? {}, c = payload.comment ?? {};
      if (payload.action !== "created") return touch(event, payload, common);
      return {
        kind: "comment", action: "created", ...common, on: is.pull_request ? "pr" : "issue", number: Number(is.number),
        title: str(is.title), url: str(c.html_url), author: str(c.user?.login), body: str(c.body, BODY),
      };
    }
    case "pull_request_review_comment": {
      const pr = payload.pull_request ?? {}, c = payload.comment ?? {};
      if (payload.action !== "created") return touch(event, payload, common);
      return {
        kind: "comment", action: "created", ...common, on: "pr", number: Number(pr.number), title: str(pr.title),
        url: str(c.html_url), author: str(c.user?.login), body: str(c.body, BODY), path: str(c.path),
      };
    }
    case "pull_request_review": {
      const pr = payload.pull_request ?? {}, rv = payload.review ?? {};
      if (payload.action !== "submitted") return touch(event, payload, common);
      return {
        kind: "review", action: "submitted", ...common, number: Number(pr.number), title: str(pr.title),
        url: str(rv.html_url), author: str(rv.user?.login), state: str(rv.state).toLowerCase(), body: str(rv.body, BODY),
      };
    }
    case "check_suite": {
      const cs = payload.check_suite ?? {};
      if (payload.action !== "completed") return null;
      const sha = str(cs.head_sha);
      return {
        kind: "check", action: "completed", ...common, source: "check_suite", name: str(cs.app?.name), conclusion: str(cs.conclusion),
        branch: str(cs.head_branch), sha, prs: prNumbers(cs.pull_requests), url: `https://github.com/${repo}/commit/${sha}/checks`,
        author: str(payload.sender?.login),
      };
    }
    case "workflow_run": {
      const wr = payload.workflow_run ?? {};
      if (payload.action !== "completed") return touch(event, payload, common);
      return {
        kind: "check", action: "completed", ...common, source: "workflow_run", name: str(wr.name), conclusion: str(wr.conclusion),
        branch: str(wr.head_branch), sha: str(wr.head_sha), prs: prNumbers(wr.pull_requests), url: str(wr.html_url),
        author: str(wr.triggering_actor?.login ?? wr.actor?.login), trigger: str(wr.event),
      };
    }
    case "push": {
      const def = r?.default_branch;
      if (!def || payload.ref !== `refs/heads/${def}` || payload.deleted) return null;
      return {
        kind: "push", action: "pushed", ...common, branch: str(def), sha: str(payload.after), before: str(payload.before),
        commits: Array.isArray(payload.commits) ? payload.commits.length : 0, message: firstLine(payload.head_commit?.message),
        forced: !!payload.forced, url: str(payload.compare), author: str(payload.pusher?.name ?? payload.sender?.login),
      };
    }
    case "pull_request": {
      const pr = payload.pull_request ?? {};
      if (!PR_ACTIONS.has(payload.action)) return touch(event, payload, common);
      return {
        kind: "pr", action: payload.action, ...common, number: Number(pr.number), title: str(pr.title), url: str(pr.html_url),
        author: str(pr.user?.login), draft: !!pr.draft, merged: !!pr.merged, base: str(pr.base?.ref),
        head: str(pr.head?.label ?? pr.head?.ref), sha: str(pr.head?.sha), ...label,
      };
    }
  }
  return null;
}

/** GitHub Apps get these for their own installations; they carry an account, not a repository. */
function installation(event: string, payload: any): InstallEvent | null {
  const inst = payload?.installation, owner = inst?.account?.login;
  if (typeof owner !== "string" || !INSTALL_ACTIONS.has(payload.action)) return null;
  const list = event === "installation" ? payload.repositories
    : payload.action === "removed" ? payload.repositories_removed : payload.repositories_added;
  const repos = Array.isArray(list) ? list.map((r: any) => str(r?.full_name)).filter(Boolean) : [];
  return {
    kind: "install", action: payload.action, repo: `${owner}/*`, private: true, sender: str(payload.sender?.login),
    app: str(inst.app_slug), installation: Number(inst.id) || 0, selection: str(inst.repository_selection ?? payload.repository_selection),
    repos: repos.slice(0, 100), count: repos.length,
  };
}

const prNumbers = (list: unknown): number[] =>
  Array.isArray(list) ? list.map((p: any) => Number(p?.number)).filter(Number.isFinite) : [];

/**
 * What a stream client that didn't send `"all": true` gets: exactly what the first version of the
 * hub kept (PR and issue lifecycle, pings), so older consumers never see a kind they don't know.
 */
export function isClassic(ev: HookEvent): boolean {
  if (ev.kind === "ping") return true;
  if (ev.kind === "pr") return ["opened", "reopened", "ready_for_review", "converted_to_draft", "closed"].includes(ev.action);
  if (ev.kind === "issue") return ["opened", "reopened", "closed"].includes(ev.action);
  return false;
}

/** Keyless clients see an event only when GitHub marked its repo public (`private: false`). */
export const isPublic = (ev: HookEvent) => (ev as { private?: boolean }).private === false;

/** `touch: true` lets `touch` events through (see TouchEvent). Nothing in the hub's MCP or default paths sets it. */
export type Filter = { repos?: string[]; kinds?: string[]; actions?: string[]; touch?: boolean };

/** Same rules as the CLI: repo is owner/name or owner/*; kinds default to everything but ping (and touch, which is opt-in). */
export function matches(f: Filter, ev: HookEvent): boolean {
  if (ev.kind === "touch" && f.touch !== true) return false;
  const kinds = f.kinds?.length ? f.kinds : null;
  if (kinds ? !kinds.includes(ev.kind) : ev.kind === "ping") return false;
  if (f.actions?.length && !f.actions.includes(ev.action)) return false;
  if (f.repos?.length) {
    const repo = ev.repo.toLowerCase();
    const ok = f.repos.some(r => {
      const want = r.toLowerCase();
      return want.endsWith("/*") ? repo.startsWith(want.slice(0, -1)) : want === repo;
    });
    if (!ok) return false;
  }
  return true;
}

/** The first frame a stream client sends. Only these fields are read; anything else is ignored. */
export type FirstFrame = { auth?: unknown; since?: unknown; all?: unknown; touch?: unknown; kinds?: unknown };

/** True when the client asked for `touch` events: `"touch": true`, or `"touch"` among its `kinds`. */
export const wantsTouch = (f: FirstFrame): boolean =>
  f.touch === true || (Array.isArray(f.kinds) && f.kinds.includes("touch"));

/** What a socket remembers about its client (kept across hibernation; old sockets lack `all` and `touch`). */
export type Visibility = { access?: "key" | "public"; all?: boolean; touch?: boolean };

/**
 * Does a stream client get this event? `touch` events only with the opt-in; everything else by the existing rules
 * (keyless: public repos only; without `all`: the classic kinds only).
 */
export function visibleTo(a: Visibility, ev: HookEvent): boolean {
  if (a.access === "public" && !isPublic(ev)) return false;
  if (ev.kind === "touch") return a.touch === true;
  return !!a.all || isClassic(ev);
}

/** The `hello` frame that ends the replay. The field names are the protocol; old clients ignore `version`, `protocol` and `epoch`. */
export const helloFrame = (last: number, first: number, more: boolean, epoch: string, version: string, protocol: number): string =>
  JSON.stringify({ type: "hello", last, first, more, version, protocol, epoch });

/** The part of Durable Object SQL storage `ensureEpoch` needs (`ctx.storage.sql.exec`). */
export type SqlExec = (query: string, ...bindings: unknown[]) => { toArray(): any[] };

/**
 * The hub's epoch: a random id made once, when the log's storage is first created, and kept in `meta`. A client that
 * sees it change knows the log was reset, even if the new log has grown past its old cursor (`last < since` cannot
 * tell). Same storage, same epoch: it survives hibernation, eviction and redeploys.
 */
export function ensureEpoch(exec: SqlExec): string {
  exec("CREATE TABLE IF NOT EXISTS meta (k TEXT PRIMARY KEY, v TEXT)");
  const fresh = [...crypto.getRandomValues(new Uint8Array(12))].map(b => b.toString(16).padStart(2, "0")).join("");
  exec("INSERT OR IGNORE INTO meta (k, v) VALUES ('epoch', ?)", fresh);
  return String(exec("SELECT v FROM meta WHERE k = 'epoch'").toArray()[0].v);
}

/**
 * Matching events after `since`, oldest first, at most `limit`. `next_since` is where to continue: the last event
 * returned when the limit cut the list short, otherwise the last seq looked at. `rows` must be in seq order.
 */
export function selectEvents(rows: Iterable<{ seq: number; event: HookEvent }>, since: number, filter: Filter, limit: number, access: "key" | "public"): { events: { seq: number; event: HookEvent }[]; next_since: number } {
  const events: { seq: number; event: HookEvent }[] = [];
  let next = since;
  for (const r of rows) {
    if ((access === "key" || isPublic(r.event)) && matches(filter, r.event)) {
      if (events.length >= limit) break;
      events.push(r);
    }
    next = r.seq;
  }
  return { events, next_since: next };
}
