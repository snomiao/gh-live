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
export type HookEvent = PrEvent | IssueEvent | CommentEvent | ReviewEvent | CheckEvent | PushEvent | PingEvent | InstallEvent;
export type Kind = HookEvent["kind"];
export const KINDS: Kind[] = ["pr", "issue", "comment", "review", "check", "push", "ping", "install"];

/** The GitHub events a webhook should send for every kind above. */
export const GITHUB_EVENTS = ["pull_request", "issues", "issue_comment", "pull_request_review", "pull_request_review_comment", "check_suite", "workflow_run", "push"];

const INSTALL_ACTIONS = new Set(["created", "deleted", "suspend", "unsuspend", "new_permissions_accepted", "added", "removed"]);
const PR_ACTIONS = new Set(["opened", "reopened", "ready_for_review", "converted_to_draft", "closed", "synchronize", "labeled", "unlabeled"]);
const ISSUE_ACTIONS = new Set(["opened", "reopened", "closed", "labeled", "unlabeled"]);
const TITLE = 300, BODY = 1000;
const str = (v: unknown, max = TITLE) => String(v ?? "").slice(0, max);
const firstLine = (v: unknown) => str(String(v ?? "").split("\n")[0]);

/** The fields consumers need, or null for events nobody watches. */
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
      if (!ISSUE_ACTIONS.has(payload.action) || is.pull_request) return null;
      return {
        kind: "issue", action: payload.action, ...common, number: Number(is.number), title: str(is.title),
        url: str(is.html_url), author: str(is.user?.login), reason: str(is.state_reason), ...label,
      };
    }
    case "issue_comment": {
      const is = payload.issue ?? {}, c = payload.comment ?? {};
      if (payload.action !== "created") return null;
      return {
        kind: "comment", action: "created", ...common, on: is.pull_request ? "pr" : "issue", number: Number(is.number),
        title: str(is.title), url: str(c.html_url), author: str(c.user?.login), body: str(c.body, BODY),
      };
    }
    case "pull_request_review_comment": {
      const pr = payload.pull_request ?? {}, c = payload.comment ?? {};
      if (payload.action !== "created") return null;
      return {
        kind: "comment", action: "created", ...common, on: "pr", number: Number(pr.number), title: str(pr.title),
        url: str(c.html_url), author: str(c.user?.login), body: str(c.body, BODY), path: str(c.path),
      };
    }
    case "pull_request_review": {
      const pr = payload.pull_request ?? {}, rv = payload.review ?? {};
      if (payload.action !== "submitted") return null;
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
      if (payload.action !== "completed") return null;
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
      if (!PR_ACTIONS.has(payload.action)) return null;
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

export type Filter = { repos?: string[]; kinds?: string[]; actions?: string[] };

/** Same rules as the CLI: repo is owner/name or owner/*; kinds default to everything but ping. */
export function matches(f: Filter, ev: HookEvent): boolean {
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
