#!/usr/bin/env bun
// Parity harness (spec 1.4, 7.6, 8): runs real gh and gh-live (GH_LIVE_EXPERIMENTAL=1) over a case list, diffs the
// stdout bytes and the exit code, and prints a table per feature. Read-only: every case is a list or view command.
//
//   bun scripts/parity.ts                      # every case
//   bun scripts/parity.ts --feature RunListText --verbose
//   bun scripts/parity.ts --timing             # median-of-5 wall clock, gh vs gh-live
//
// Env: GH_LIVE_BIN (default cli/target/release/gh-live), GH_REAL (default: gh on PATH, resolved once).
// Never prints tokens or the hub key: only argv, stdout and exit codes of read-only commands are compared.
import { spawn, which } from "bun";
import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

const ROOT = resolve(dirname(import.meta.path), "..");
const GH_LIVE = process.env.GH_LIVE_BIN ?? join(ROOT, "cli/target/release/gh-live");
const GH = process.env.GH_REAL ?? which("gh") ?? "gh";
const NOW = process.env.GH_LIVE_NOW ?? "wall clock at each spawn";

type Case = { feature: string; argv: string[] };
const cases: Case[] = [];
const add = (feature: string, ...argv: string[]) => cases.push({ feature, argv });

// ---------------------------------------------------------------------------------------------------------------
// Repos: snomiao/otoji, snomiao/agent-yes, snolab/{lianki,CapsLockX,liagent,caye} plus public repos for volume.
const OTOJI = "snomiao/otoji";
const AY = "snomiao/agent-yes";
const LIANKI = "snolab/lianki";
const CLX = "snolab/CapsLockX";
const LIAGENT = "snolab/liagent";
const CAYE = "snolab/caye";

const PR_LIST_FIELDS = "number title state isDraft closed headRefName baseRefName headRefOid author labels assignees createdAt updatedAt closedAt mergedAt url id body milestone isCrossRepository headRepositoryOwner".split(" ");
const PR_VIEW_EXTRA = "reviewDecision mergeable mergeStateStatus additions deletions changedFiles statusCheckRollup latestReviews reviewRequests mergedBy baseRefOid headRepository".split(" ");
const ISSUE_FIELDS = "number title state stateReason closed labels assignees author milestone createdAt updatedAt closedAt body url id".split(" ");
const RUN_FIELDS = "attempt conclusion createdAt databaseId displayTitle event headBranch headSha name number startedAt status updatedAt url workflowDatabaseId workflowName".split(" ");

// ---- pr list text
for (const [r, ...a] of [
  [OTOJI], [OTOJI, "-L", "1"], [OTOJI, "-L", "3"], [OTOJI, "-L", "150"], [OTOJI, "-B", "main"], [OTOJI, "-s", "open"],
  [AY], [AY, "-L", "50"], [AY, "-L", "5"], [AY, "-L100"], [AY, "-L", "101"], [AY, "--limit=7"], [AY, "-B", "main"],
  [AY, "-H", "fix/strict-room-minimum"], [AY, "-H", "feat/ls-idle"], [AY, "--state=open", "-L", "12"], [AY, "-sopen"],
  [LIANKI], [LIANKI, "-L", "100"], [LIANKI, "-B", "main"], [LIANKI, "-L", "10"], [LIANKI, "-L", "2"],
  [CLX], [CAYE], [LIAGENT], [LIANKI, "-B", "no-such-branch"], [AY, "--base", "main", "--limit", "9"],
  ["cli/cli", "-L", "30"], ["cli/cli", "-L", "100"], ["cli/cli", "-L", "120"], ["jqlang/jq", "-L", "20"], ["sindresorhus/execa"],
] as string[][]) add("PrListText", "pr", "list", "-R", r, ...a);
add("PrListText", "pr", "list", "--repo", AY, "-L", "4");
add("PrListText", "pr", "list", "--repo=" + AY, "-L", "6");

// ---- pr list json
add("PrListJson", "pr", "list", "-R", AY, "--json", PR_LIST_FIELDS.join(","));
add("PrListJson", "pr", "list", "-R", OTOJI, "--json", PR_LIST_FIELDS.join(","));
add("PrListJson", "pr", "list", "-R", LIANKI, "--json", PR_LIST_FIELDS.join(","), "-L", "100");
add("PrListJson", "pr", "list", "-R", CLX, "--json", PR_LIST_FIELDS.join(","));
for (const f of PR_LIST_FIELDS) add("PrListJson", "pr", "list", "-R", f === "labels" || f === "author" ? AY : LIANKI, "--json", f, "-L", "12");
for (const [r, f, ...a] of [
  [AY, "number,title,state,labels,author"], [AY, "title,number"], [AY, "number,isCrossRepository,headRepositoryOwner,headRefName"],
  [OTOJI, "number,isDraft,state,closed", "-L", "3"], [LIANKI, "number,createdAt,updatedAt,closedAt,mergedAt", "-L", "50"],
  [LIAGENT, "number"], [CAYE, "number,isDraft,state,author"], [CLX, "number,labels,assignees,milestone"],
  [AY, "number,body", "-L", "3"], [AY, "number,url,id", "-B", "main"], [AY, "number", "-H", "feat/ls-idle"],
  [AY, "number,title", "-L", "101"], ["cli/cli", "number,labels,assignees,milestone,author", "-L", "30"],
  ["cli/cli", "number,headRepositoryOwner,isCrossRepository", "-L", "100"], ["cli/cli", "number,body,title", "-L", "120"],
  ["jqlang/jq", PR_LIST_FIELDS.join(","), "-L", "10"], [AY, "number,title", "-B", "no-such-branch"], [AY, "number,state,number"],
] as string[][]) add("PrListJson", "pr", "list", "-R", r, "--json", f, ...a);

// ---- issue list text
for (const [r, ...a] of [
  [AY], [AY, "-L", "3"], [AY, "-L", "50"], [AY, "-L100"], [AY, "-L", "101"], [AY, "--limit=5"], [AY, "-s", "open"], [AY, "--state=open"], [AY, "-sopen", "-L", "4"],
  [LIANKI], [LIANKI, "-L", "1"], [LIANKI, "-L", "200"], [CLX], [CAYE], [LIAGENT], [OTOJI],
  ["cli/cli", "-L", "30"], ["cli/cli", "-L", "100"], ["cli/cli", "-L", "130"], ["cli/cli"],
  ["jqlang/jq"], ["jqlang/jq", "-L", "50"], ["BurntSushi/ripgrep", "-L", "25"], ["junegunn/fzf", "-L", "40"], ["sindresorhus/execa", "-L", "8"],
  ["koalaman/shellcheck", "-L", "15"], ["cli/cli", "-L", "2"],
] as string[][]) add("IssueListText", "issue", "list", "-R", r, ...a);

// ---- issue list json
add("IssueListJson", "issue", "list", "-R", AY, "--json", ISSUE_FIELDS.join(","));
add("IssueListJson", "issue", "list", "-R", LIANKI, "--json", ISSUE_FIELDS.join(","));
add("IssueListJson", "issue", "list", "-R", "cli/cli", "--json", ISSUE_FIELDS.join(","), "-L", "20");
add("IssueListJson", "issue", "list", "-R", "jqlang/jq", "--json", ISSUE_FIELDS.join(","), "-L", "20");
for (const f of ISSUE_FIELDS) add("IssueListJson", "issue", "list", "-R", f === "milestone" || f === "assignees" ? "jqlang/jq" : AY, "--json", f, "-L", "15");
for (const [r, f, ...a] of [
  [AY, "number,title,state,labels,author"], [AY, "title,number"], [LIANKI, "number,stateReason,closed"], [CLX, "number"],
  [CAYE, "number"], [LIAGENT, "number,title"], [OTOJI, "number"], [AY, "number,body", "-L", "3"], [AY, "number", "-L", "101"],
  ["cli/cli", "number,labels,assignees,author", "-L", "100"], ["cli/cli", "number,milestone,state", "-L", "130"],
  ["BurntSushi/ripgrep", "number,labels,author,createdAt", "-L", "25"], [AY, "number,state,number"],
] as string[][]) add("IssueListJson", "issue", "list", "-R", r, "--json", f, ...a);

// ---- run list text and json
const RUN_REPOS = [LIAGENT, CLX, LIANKI, AY, OTOJI];
for (const [r, ...a] of [
  [LIAGENT], [LIAGENT, "-L", "5"], [LIAGENT, "-L", "100"], [LIAGENT, "-b", "main"], [LIAGENT, "-e", "push"], [LIAGENT, "-e", "pull_request"],
  [LIAGENT, "-s", "failure"], [LIAGENT, "-s", "success"], [LIAGENT, "-s", "completed"], [LIAGENT, "-u", "snomiao"], [LIAGENT, "-s", "cancelled"],
  [LIAGENT, "-c", "e01e79b66e34dadfa7cc44a0d53e4004e8887edb"], [LIAGENT, "-b", "up/presence"], [LIAGENT, "-e", "workflow_dispatch", "-L", "3"],
  [LIAGENT, "-L", "150"], [LIAGENT, "--branch=main", "--event=push", "--limit=4"], [LIAGENT, "-bmain", "-L2"],
  [CLX], [CLX, "-L", "100"], [CLX, "-e", "schedule", "-L", "10"], [CLX, "-s", "cancelled"], [CLX, "-s", "failure", "-L", "7"], [CLX, "-e", "dynamic"],
  [CLX, "-b", "main", "-s", "success", "-L", "3"],
  [LIANKI], [LIANKI, "-L", "100"], [LIANKI, "-s", "skipped"], [LIANKI, "-e", "merge_group", "-L", "6"], [LIANKI, "-e", "issue_comment", "-L", "5"],
  [LIANKI, "-s", "failure", "-e", "schedule"], [LIANKI, "-L", "101"], [LIANKI, "-u", "snomiao", "-L", "15"],
  [AY, "-L", "5"], [AY, "-e", "release", "-L", "10"], [AY, "-s", "cancelled"], [AY, "-e", "schedule", "-s", "success", "-L", "4"], [AY, "-b", "release", "-L", "6"],
  [AY, "-s", "failure", "-L", "8"], [AY, "-e", "workflow_dispatch", "-L", "9"],
  [OTOJI, "-s", "cancelled"], [OTOJI, "-s", "action_required"], [OTOJI, "-e", "schedule", "-L", "8"], [OTOJI, "-s", "success", "-e", "push", "-L", "6"],
  [OTOJI, "-b", "feat/win32-arm64-native"], [OTOJI, "-b", "main", "-L", "5"], [CAYE], [LIAGENT, "-s", "queued"], [LIAGENT, "-s", "in_progress"],
  ["cli/cli", "-s", "failure", "-e", "schedule", "-L", "6"], ["jqlang/jq", "-s", "success", "-L", "12"], ["BurntSushi/ripgrep", "-e", "push", "-s", "success", "-L", "5"],
] as string[][]) add("RunListText", "run", "list", "-R", r, ...a);
for (const f of RUN_FIELDS) add("RunListJson", "run", "list", "-R", LIAGENT, "--json", f, "-L", "6");
add("RunListJson", "run", "list", "-R", LIAGENT, "--json", RUN_FIELDS.join(","));
add("RunListJson", "run", "list", "-R", CLX, "--json", RUN_FIELDS.join(","), "-L", "40");
add("RunListJson", "run", "list", "-R", LIANKI, "--json", RUN_FIELDS.join(","), "-L", "100");
add("RunListJson", "run", "list", "-R", AY, "--json", RUN_FIELDS.join(","), "-L", "5", "-s", "success", "-e", "schedule");
add("RunListJson", "run", "list", "-R", CAYE, "--json", "databaseId");
// Inputs gh rejects or reads differently: gh-live must hand every one of them to gh (same stdout, same exit code).
add("RunListJson", "run", "list", "-R", OTOJI, "-L", "2", "--json", "databaseId", "--json", "status");
add("RunListJson", "run", "list", "-R", OTOJI, "-L", "2", "--json", "databaseId, status");
add("RunListText", "run", "list", "-R", OTOJI, "-L", "3", "-s", "");
add("RunViewJson", "run", "view", "48755068437", "-R", OTOJI, "--json", "databaseId", "--json", "status");
add("PrChecksJson", "pr", "checks", "176", "-R", OTOJI, "--json", "name", "--json", "bucket");
add("PrListJson", "pr", "list", "-R", AY, "-L", "1", "--json", "number, title");
add("PrListText", "pr", "list", "-R", AY + ".git", "-L", "1");
add("PrListText", "pr", "list", "-R", " " + AY, "-L", "1");
add("PrListText", "pr", "list", "-R", "HTTPS://github.com/" + AY, "-L", "1");
add("PrListText", "pr", "list", "-R", OTOJI, "-L", "9223372036854775808");
for (const [r, f, ...a] of [
  [LIAGENT, "databaseId,status,conclusion"], [LIAGENT, "status,conclusion,databaseId,name"], [CLX, "databaseId,workflowName,headBranch,event", "-L", "30"],
  [LIANKI, "databaseId,displayTitle,workflowName", "-L", "100"], [LIANKI, "databaseId,createdAt,startedAt,updatedAt", "-e", "merge_group", "-L", "6"],
  [AY, "databaseId,attempt,number", "-s", "cancelled"], [OTOJI, "databaseId,attempt,conclusion", "-s", "action_required"], [OTOJI, "databaseId,headSha,url", "-b", "main", "-L", "5"],
  [LIAGENT, "databaseId", "-L", "150"], [LIAGENT, "databaseId", "-s", "failure"], [LIAGENT, "databaseId", "-e", "workflow_dispatch"], [LIAGENT, "workflowDatabaseId,workflowName,name", "-L", "12"],
  [LIAGENT, "databaseId", "-b", "no-such-branch"], [LIAGENT, "databaseId,databaseId"], ["jqlang/jq", "databaseId,workflowName,conclusion", "-s", "success", "-L", "12"],
] as string[][]) add("RunListJson", "run", "list", "-R", r, "--json", f, ...a);

// ---- pr view json
const prViewAll = [...PR_LIST_FIELDS, ...PR_VIEW_EXTRA].join(",");
for (const [r, n] of [
  [AY, "687"], [AY, "686"], [AY, "683"], [AY, "663"], [AY, "610"], [AY, "616"], [AY, "552"], [OTOJI, "177"], [OTOJI, "176"], [OTOJI, "173"], [OTOJI, "166"],
  [LIANKI, "1201"], [LIANKI, "1184"], [LIANKI, "1203"], [LIANKI, "1125"], [CLX, "162"], [CLX, "160"], [CLX, "159"], [CLX, "99"], [LIAGENT, "48"], [LIAGENT, "10"], [CAYE, "1"],
  ["cli/cli", "124"], ["cli/cli", "9000"], ["jqlang/jq", "2000"],
] as string[][]) add("PrViewJson", "pr", "view", n, "-R", r, "--json", prViewAll);
for (const f of [...PR_LIST_FIELDS, ...PR_VIEW_EXTRA]) add("PrViewJson", "pr", "view", f === "mergedBy" || f === "latestReviews" ? "99" : f === "labels" ? "1184" : "686", "-R", f === "mergedBy" || f === "latestReviews" || f === "labels" ? (f === "labels" ? LIANKI : CLX) : AY, "--json", f);
for (const [r, n, f] of [
  [AY, "687", "number,title,state,statusCheckRollup"], [AY, "686", "reviewDecision,mergeable,mergeStateStatus"], [CLX, "99", "latestReviews,reviewRequests,mergedBy"],
  [LIANKI, "1184", "number,labels,author"], [OTOJI, "177", "statusCheckRollup,additions,deletions,changedFiles"], [AY, "616", "headRepository,headRepositoryOwner,isCrossRepository"],
  [AY, "680", "number"], [AY, "9999999", "number"], [CLX, "99", "title,number"],
] as string[][]) add("PrViewJson", "pr", "view", n, "-R", r, "--json", f);
add("PrViewJson", "pr", "view", `https://github.com/${CLX}/pull/99`, "--json", "number,title,state");
add("PrViewJson", "pr", "view", "-R", AY, "686", "--json", "number,url");
add("PrViewJson", "pr", "view", "--repo=" + AY, "686", "--json=number,url");

// ---- issue view json
const issueAll = ISSUE_FIELDS.join(",");
for (const [r, n] of [
  [AY, "677"], [AY, "648"], [AY, "603"], [AY, "602"], [AY, "599"], [AY, "641"], [LIANKI, "98"], [LIANKI, "95"], [LIANKI, "90"],
  [CLX, "114"], [CLX, "101"], [CLX, "100"], [CLX, "93"], [CLX, "91"], [CLX, "84"], [CLX, "77"], [CLX, "1"],
  ["cli/cli", "59"], ["cli/cli", "61"], ["cli/cli", "9000"], ["jqlang/jq", "2000"], ["BurntSushi/ripgrep", "1000"],
] as string[][]) add("IssueViewJson", "issue", "view", n, "-R", r, "--json", issueAll);
for (const f of ISSUE_FIELDS) add("IssueViewJson", "issue", "view", f === "milestone" || f === "assignees" ? "114" : "603", "-R", f === "milestone" || f === "assignees" ? CLX : AY, "--json", f);
for (const [r, n, f] of [
  [AY, "603", "number,title,state,labels,author"], [CLX, "114", "assignees,stateReason,closed"], [AY, "99999", "number"], [LIANKI, "98", "number,stateReason"],
  [AY, "603", "body,url,id"], [OTOJI, "1", "number"], [AY, "687", "number,title"], // 687 is a PR: gh serves it as an issue
] as string[][]) add("IssueViewJson", "issue", "view", n, "-R", r, "--json", f);
add("IssueViewJson", "issue", "view", `https://github.com/${CLX}/issues/114`, "--json", "number,title,state");

// ---- run view json
const RV_FIELDS = [...RUN_FIELDS, "jobs"];
for (const [r, id] of [
  [OTOJI, "48755323884"], [OTOJI, "48755068437"], [OTOJI, "48754947472"], [OTOJI, "48754617857"], [OTOJI, "48752277241"], [OTOJI, "48750584739"], [OTOJI, "48607228120"],
  [AY, "48751213944"], [AY, "48722342190"], [AY, "48652098622"], [AY, "48618439057"], [AY, "48704679548"],
  [LIANKI, "48755844780"], [LIANKI, "48445007597"], [LIANKI, "48441187617"], [LIANKI, "48393656138"],
  [CLX, "48616300133"], [CLX, "48385231240"], [CLX, "48385227066"], [LIAGENT, "47321558996"], [LIAGENT, "44997860815"], [LIAGENT, "41611498869"],
] as string[][]) add("RunViewJson", "run", "view", id, "-R", r, "--json", RV_FIELDS.join(","));
for (const f of RV_FIELDS) add("RunViewJson", "run", "view", "47321558996", "-R", LIAGENT, "--json", f);
for (const [r, id, f] of [
  [OTOJI, "48755068437", "jobs"], [OTOJI, "48755068437", "status,conclusion,jobs"], [AY, "48722342190", "databaseId,jobs,workflowName"],
  [LIAGENT, "44997860815", "jobs,conclusion"], [LIANKI, "48441187617", "jobs"], [CLX, "48385231240", "jobs,conclusion,status"],
  [LIAGENT, "1", "databaseId"], [LIAGENT, "47321558996", "databaseId,databaseId"], [OTOJI, "48607228120", "attempt,jobs"],
] as string[][]) add("RunViewJson", "run", "view", id, "-R", r, "--json", f);
add("RunViewJson", "run", "view", "47321558996", "-R", LIAGENT, "--json", "databaseId", "--exit-status");
add("RunViewJson", "run", "view", "44997860815", "-R", LIAGENT, "--json", "databaseId,conclusion", "--exit-status");
add("RunViewJson", "run", "view", `https://github.com/${LIAGENT}/actions/runs/44997860815`, "--json", "databaseId,conclusion");


// ---- busy public repos: milestones, assignees, reviewers, in-progress runs (their lists move; the harness retries)
for (const r of ["neovim/neovim", "rust-lang/cargo", "astral-sh/ruff", "oven-sh/bun"]) add("PrListText", "pr", "list", "-R", r, "-L", "100");
add("PrListText", "pr", "list", "-R", "neovim/neovim", "-L", "7");
add("IssueListText", "issue", "list", "-R", "neovim/neovim", "-L", "100");
add("IssueListText", "issue", "list", "-R", "BurntSushi/ripgrep", "-L", "100");
add("IssueListText", "issue", "list", "-R", "rust-lang/cargo", "-L", "60");
add("IssueListText", "issue", "list", "-R", "tokio-rs/tokio");
add("PrListJson", "pr", "list", "-R", "neovim/neovim", "--json", PR_LIST_FIELDS.join(","), "-L", "100");
add("PrListJson", "pr", "list", "-R", "rust-lang/cargo", "--json", PR_LIST_FIELDS.join(","), "-L", "100");
add("PrListJson", "pr", "list", "-R", "astral-sh/ruff", "--json", "number,labels,assignees,milestone,author", "-L", "100");
add("IssueListJson", "issue", "list", "-R", "neovim/neovim", "--json", ISSUE_FIELDS.join(","), "-L", "40");
add("IssueListJson", "issue", "list", "-R", "BurntSushi/ripgrep", "--json", ISSUE_FIELDS.join(","), "-L", "100");
add("IssueListJson", "issue", "list", "-R", "rust-lang/cargo", "--json", "number,assignees,labels,milestone", "-L", "100");
add("IssueViewJson", "issue", "view", "42431", "-R", "neovim/neovim", "--json", issueAll);
add("IssueViewJson", "issue", "view", "17453", "-R", "rust-lang/cargo", "--json", issueAll);
add("PrViewJson", "pr", "view", "42210", "-R", "neovim/neovim", "--json", prViewAll);
add("PrViewJson", "pr", "view", "15117", "-R", "rust-lang/cargo", "--json", prViewAll);
add("PrViewJson", "pr", "view", "17892", "-R", "rust-lang/cargo", "--json", prViewAll);
for (const r of ["neovim/neovim", "cli/cli", "microsoft/vscode"]) {
  add("RunListText", "run", "list", "-R", r, "-s", "in_progress", "-L", "5");
  add("RunListText", "run", "list", "-R", r, "-s", "queued", "-L", "5");
}
add("RunListJson", "run", "list", "-R", "neovim/neovim", "--json", RUN_FIELDS.join(","), "-s", "in_progress", "-L", "5");
add("RunListJson", "run", "list", "-R", "microsoft/vscode", "--json", RUN_FIELDS.join(","), "-s", "queued", "-L", "5");


// ---- pagination beyond 100 items, URL and mixed-case -R, renamed repos (redirects)
add("PrListText", "pr", "list", "-R", "neovim/neovim", "-L", "150");
add("PrListText", "pr", "list", "-R", "rust-lang/cargo", "-L", "130");
add("PrListJson", "pr", "list", "-R", "neovim/neovim", "--json", "number,title,labels,author", "-L", "150");
add("IssueListText", "issue", "list", "-R", "neovim/neovim", "-L", "230");
add("IssueListJson", "issue", "list", "-R", "neovim/neovim", "--json", "number,title,labels", "-L", "230");
add("RunListText", "run", "list", "-R", LIANKI, "-L", "150", "-s", "success");
add("RunListJson", "run", "list", "-R", LIANKI, "--json", "databaseId,conclusion,workflowName", "-L", "230", "-s", "success");
add("RunListText", "run", "list", "-R", "cli/cli", "-L", "250", "-s", "success", "-e", "schedule");
add("PrListText", "pr", "list", "-R", "https://github.com/" + AY, "-L", "6");
add("PrListText", "pr", "list", "-R", "SNOMIAO/Agent-Yes", "-L", "6");
add("PrListJson", "pr", "list", "-R", "SNOMIAO/Agent-Yes", "--json", "number,url,headRepositoryOwner", "-L", "6");
add("IssueListText", "issue", "list", "-R", "Snomiao/AGENT-YES", "-L", "6");
add("IssueListJson", "issue", "list", "-R", "snolab/LIANKI", "--json", "number,url,author");
add("RunListText", "run", "list", "-R", "SNOLAB/liagent", "-L", "5");
add("RunListJson", "run", "list", "-R", "SNOLAB/liagent", "--json", "databaseId,url,workflowName", "-L", "5");
add("PrViewJson", "pr", "view", "686", "-R", "SNOMIAO/agent-yes", "--json", "number,url,title,headRepository");
add("IssueViewJson", "issue", "view", "603", "-R", "SnoMiao/Agent-Yes", "--json", "number,url,title");
add("RunViewJson", "run", "view", "47321558996", "-R", "SNOLAB/LIAGENT", "--json", "databaseId,url,workflowName,jobs");
add("PrListText", "pr", "list", "-R", "stedolan/jq", "-L", "5");
add("PrListJson", "pr", "list", "-R", "stedolan/jq", "--json", "number,url", "-L", "5");
add("IssueListText", "issue", "list", "-R", "stedolan/jq", "-L", "5");
add("IssueListJson", "issue", "list", "-R", "stedolan/jq", "--json", "number,url", "-L", "5");
add("RunListText", "run", "list", "-R", "stedolan/jq", "-L", "5", "-s", "success");
add("RunListJson", "run", "list", "-R", "stedolan/jq", "--json", "databaseId,url", "-L", "5", "-s", "success");
add("PrViewJson", "pr", "view", "2000", "-R", "stedolan/jq", "--json", "number,url,title");
add("IssueViewJson", "issue", "view", "2000", "-R", "stedolan/jq", "--json", "number,url,title");

// ---------------------------------------------------------------------------------------------------------------
// PARITY-B: the experimental text features (pr view, issue view, run view text), pr checks, run watch, checks --watch.
const CHECKS_PRS: [string, string][] = [
  [OTOJI, "176"], [OTOJI, "174"], [OTOJI, "169"], [OTOJI, "173"], [OTOJI, "172"], [OTOJI, "168"], [OTOJI, "166"], [OTOJI, "165"],
  [OTOJI, "164"], [OTOJI, "163"], [OTOJI, "161"], [OTOJI, "167"], [OTOJI, "170"],
  [AY, "687"], [AY, "686"], [AY, "650"], [AY, "685"], [AY, "680"], [AY, "683"], [AY, "681"], [AY, "678"],
  [LIANKI, "1182"], [LIANKI, "1200"], [LIANKI, "1194"], [LIANKI, "1204"], [LIANKI, "1203"], [LIANKI, "1202"],
  [CLX, "149"], [CLX, "161"], [CLX, "159"], [CLX, "147"], [CLX, "160"], [LIAGENT, "50"], [LIAGENT, "49"], [LIAGENT, "48"],
  ["neovim/neovim", "43152"], ["neovim/neovim", "43150"], ["neovim/neovim", "43184"], ["neovim/neovim", "43160"],
  ["rust-lang/cargo", "17820"], ["rust-lang/cargo", "17727"], ["rust-lang/cargo", "17673"], ["astral-sh/ruff", "31760"],
  ["astral-sh/ruff", "31759"], ["oven-sh/bun", "50459"], ["oven-sh/bun", "50487"], ["cli/cli", "14927"], ["microsoft/vscode", "353083"],
  ["microsoft/vscode", "353067"], ["microsoft/vscode", "353069"], ["nodejs/node", "68142"], ["nodejs/node", "68143"],
  ["tokio-rs/tokio", "8905"], ["jqlang/jq", "3832"], ["BurntSushi/ripgrep", "3652"],
];
const CHECK_FIELDS = "bucket completedAt description event link name startedAt state workflow".split(" ");
for (const [r, n] of CHECKS_PRS) add("PrChecksText", "pr", "checks", n, "-R", r);
add("PrChecksText", "pr", "checks", `https://github.com/${AY}/pull/686`);
add("PrChecksText", "pr", "checks", "-R", AY, "680");
add("PrChecksText", "pr", "checks", "--repo=" + OTOJI, "166");
add("PrChecksText", "pr", "checks", "166", "-R", "SNOMIAO/Otoji");
add("PrChecksText", "pr", "checks", "99999999", "-R", AY);
add("PrChecksText", "pr", "checks", "1", "-R", "snomiao/no-such-repo-xyz");
for (const [r, n] of CHECKS_PRS) add("PrChecksJson", "pr", "checks", n, "-R", r, "--json", CHECK_FIELDS.join(","));
for (const f of CHECK_FIELDS) add("PrChecksJson", "pr", "checks", "166", "-R", OTOJI, "--json", f);
for (const f of CHECK_FIELDS) add("PrChecksJson", "pr", "checks", "680", "-R", AY, "--json", f);
for (const [r, n, f] of [
  [OTOJI, "165", "name,state,bucket"], [AY, "686", "name,workflow,event"], [AY, "680", "name,bucket,link"], [LIANKI, "1203", "name,bucket,startedAt,completedAt"],
  [CLX, "149", "name,state,description,link"], ["neovim/neovim", "43184", "name,bucket,state"], ["oven-sh/bun", "50459", "name,state,description,link,bucket"],
  ["nodejs/node", "68142", "name,state,description,event"], ["rust-lang/cargo", "17820", "name,state,description,link"], ["astral-sh/ruff", "31760", "name,bucket"],
  [LIAGENT, "50", "name,bucket,state"], [OTOJI, "166", "name,name"], [OTOJI, "166", "no-such-field"], [AY, "99999999", "name"],
] as string[][]) add("PrChecksJson", "pr", "checks", n, "-R", r, "--json", f);

add("PrChecksWatch", "pr", "checks", "--watch", "686", "-R", AY);
for (const [r, n] of [[OTOJI, "176"], [OTOJI, "169"], [AY, "687"], [AY, "685"], [LIANKI, "1182"], [LIANKI, "1194"], [CLX, "160"], [LIAGENT, "49"], [LIAGENT, "48"], [OTOJI, "168"], [AY, "676"], [AY, "675"],
  [OTOJI, "170"], [OTOJI, "167"], [CLX, "157"], [CLX, "156"], [LIANKI, "1201"], [LIANKI, "1199"], [LIAGENT, "47"], [LIAGENT, "46"], [AY, "674"], [CLX, "155"]]) add("PrChecksWatch", "pr", "checks", "--watch", n, "-R", r);
add("PrChecksWatch", "pr", "checks", "--watch", "-i", "1", "686", "-R", AY);
add("PrChecksWatch", "pr", "checks", "686", "-R", AY, "--watch", "--interval=5");
add("PrChecksWatch", "pr", "checks", "--watch", "--fail-fast", "686", "-R", AY);
add("PrChecksWatch", "pr", "checks", "--watch", "680", "-R", AY); // finished, six failures: exit 1
add("PrChecksWatch", "pr", "checks", "--watch", "166", "-R", OTOJI);
add("PrChecksWatch", "pr", "checks", "--watch", "--fail-fast", "680", "-R", AY);
add("PrChecksWatch", "pr", "checks", "--watch", "1203", "-R", LIANKI);
add("PrChecksWatch", "pr", "checks", "--watch", "149", "-R", CLX);

// pr view text
const PR_TEXT: [string, string][] = [
  [AY, "687"], [AY, "686"], [AY, "683"], [AY, "663"], [AY, "610"], [AY, "616"], [AY, "552"], [AY, "680"], [AY, "650"], [OTOJI, "177"], [OTOJI, "176"],
  [OTOJI, "173"], [OTOJI, "166"], [OTOJI, "165"], [LIANKI, "1201"], [LIANKI, "1184"], [LIANKI, "1203"], [LIANKI, "1125"], [LIANKI, "1200"], [CLX, "162"],
  [CLX, "160"], [CLX, "159"], [CLX, "99"], [CLX, "149"], [CLX, "147"], [LIAGENT, "48"], [LIAGENT, "10"], [LIAGENT, "50"], [CAYE, "1"],
  ["cli/cli", "124"], ["cli/cli", "9000"], ["jqlang/jq", "2000"], ["neovim/neovim", "42210"], ["rust-lang/cargo", "15117"], ["rust-lang/cargo", "17892"],
  ["astral-sh/ruff", "31760"], ["oven-sh/bun", "50459"], ["nodejs/node", "68142"], ["tokio-rs/tokio", "8905"], ["BurntSushi/ripgrep", "3652"],
  ["microsoft/vscode", "353069"], ["neovim/neovim", "43184"],
];
for (const [r, n] of PR_TEXT) add("PrViewText", "pr", "view", n, "-R", r);
add("PrViewText", "pr", "view", `https://github.com/${CLX}/pull/99`);
add("PrViewText", "pr", "view", "-R", AY, "686");
add("PrViewText", "pr", "view", "--repo=" + AY, "686");
add("PrViewText", "pr", "view", "686", "-R", "SNOMIAO/Agent-Yes");
add("PrViewText", "pr", "view", "9999999", "-R", AY);
add("PrViewText", "pr", "view", "2000", "-R", "stedolan/jq");

// issue view text
const ISSUE_TEXT: [string, string][] = [
  [AY, "677"], [AY, "648"], [AY, "603"], [AY, "602"], [AY, "599"], [AY, "641"], [AY, "687"], [LIANKI, "98"], [LIANKI, "95"], [LIANKI, "90"],
  [CLX, "114"], [CLX, "101"], [CLX, "100"], [CLX, "93"], [CLX, "91"], [CLX, "84"], [CLX, "77"], [CLX, "1"],
  ["cli/cli", "59"], ["cli/cli", "61"], ["cli/cli", "9000"], ["jqlang/jq", "2000"], ["BurntSushi/ripgrep", "1000"], ["neovim/neovim", "42431"],
  ["rust-lang/cargo", "17453"], ["junegunn/fzf", "1"], ["junegunn/fzf", "3000"], ["koalaman/shellcheck", "1000"], ["tokio-rs/tokio", "1000"], ["cli/cli", "1"],
];
for (const [r, n] of ISSUE_TEXT) add("IssueViewText", "issue", "view", n, "-R", r);
// issue type, parent, sub-issues, blocking
for (const [r, n] of [["microsoft/vscode", "342934"], ["microsoft/vscode", "353081"], ["dotnet/runtime", "138400"], ["dotnet/runtime", "136560"], ["cli/cli", "14510"],
  ["cli/cli", "10093"], ["cli/cli", "14309"], ["astral-sh/ruff", "28070"], ["astral-sh/ruff", "15584"], ["astral-sh/ruff", "18972"], ["astral-sh/ruff", "30022"],
  ["astral-sh/ruff", "1773"], ["vercel/next.js", "103222"]]) add("IssueViewText", "issue", "view", n, "-R", r);
add("IssueViewText", "issue", "view", `https://github.com/${CLX}/issues/114`);
add("IssueViewText", "issue", "view", "-R", AY, "603");
add("IssueViewText", "issue", "view", "603", "-R", "SnoMiao/Agent-Yes");
add("IssueViewText", "issue", "view", "99999", "-R", AY);

// run view text
const RUN_TEXT: [string, string][] = [
  [OTOJI, "48755323884"], [OTOJI, "48755068437"], [OTOJI, "48754947472"], [OTOJI, "48754617857"], [OTOJI, "48752277241"], [OTOJI, "48750584739"], [OTOJI, "48607228120"],
  [OTOJI, "48750748355"], [OTOJI, "48600550059"],
  [AY, "48751213944"], [AY, "48722342190"], [AY, "48652098622"], [AY, "48618439057"], [AY, "48704679548"], [AY, "48818726259"], [AY, "48617967507"],
  [LIANKI, "48755844780"], [LIANKI, "48445007597"], [LIANKI, "48441187617"], [LIANKI, "48393656138"], [LIANKI, "47595545461"], [LIANKI, "43096546244"], [LIANKI, "48403199862"],
  [CLX, "48616300133"], [CLX, "48385231240"], [CLX, "48385227066"], [CLX, "48584167024"], [LIAGENT, "47321558996"], [LIAGENT, "44997860815"], [LIAGENT, "41611498869"],
  [LIAGENT, "48817589984"], [LIAGENT, "44997721624"],
  ["cli/cli", "48665119916"], ["cli/cli", "48584637926"], ["cli/cli", "48600844324"], ["cli/cli", "46928231690"], ["jqlang/jq", "48714668014"], ["jqlang/jq", "48784627490"],
  ["BurntSushi/ripgrep", "46568515238"], ["rust-lang/cargo", "48765592403"], ["rust-lang/cargo", "48804509986"], ["neovim/neovim", "48795308958"],
  ["neovim/neovim", "48809701632"], ["neovim/neovim", "48814034014"], ["astral-sh/ruff", "48822201021"], ["astral-sh/ruff", "48814573999"],
  ["astral-sh/ruff", "39704038495"],
];
for (const [r, id] of RUN_TEXT) add("RunViewText", "run", "view", id, "-R", r);
for (const [r, id] of RUN_TEXT.filter((_, i) => i % 4 === 0)) add("RunViewText", "run", "view", id, "-R", r, "-v");
for (const [r, id] of RUN_TEXT.filter((_, i) => i % 5 === 2)) add("RunViewText", "run", "view", id, "-R", r, "--exit-status");
for (const [r, id] of RUN_TEXT.filter((_, i) => i % 12 === 1)) add("RunViewText", "run", "view", id, "-R", r, "--verbose", "--exit-status");
add("RunViewText", "run", "view", "-R", LIAGENT, "44997860815", "-v");
add("RunViewText", "run", "view", "44997860815", "--repo=" + LIAGENT);
add("RunViewText", "run", "view", `https://github.com/${LIAGENT}/actions/runs/44997860815`);
add("RunViewText", "run", "view", "44997860815", "-R", "SNOLAB/LIAgent");
add("RunViewText", "run", "view", "1", "-R", LIAGENT);
add("RunViewText", "run", "view", "48823319506", "-R", "cli/cli");   // in progress
add("RunViewText", "run", "view", "48809795412", "-R", "neovim/neovim", "-v"); // in progress
add("RunViewText", "run", "view", "48823041551", "-R", "astral-sh/ruff"); // in progress
add("RunViewText", "run", "view", "47899713679", "-R", "cli/cli"); // queued
add("RunViewText", "run", "view", "31123216088", "-R", "rust-lang/cargo"); // queued

// run watch on completed runs
for (const [r, id] of RUN_TEXT.filter((_, i) => i % 3 === 0)) add("RunWatch", "run", "watch", id, "-R", r);
for (const [r, id] of RUN_TEXT.filter((_, i) => i % 4 === 1)) add("RunWatch", "run", "watch", id, "-R", r, "--exit-status");
add("RunWatch", "run", "watch", "44997860815", "-R", LIAGENT, "-i", "1", "--exit-status");
add("RunWatch", "run", "watch", "44997860815", "-R", LIAGENT, "--interval=5");
add("RunWatch", "run", "watch", "1", "-R", LIAGENT);
add("RunWatch", "run", "watch", "47321558996", "-R", LIAGENT, "--exit-status");

// ---------------------------------------------------------------------------------------------------------------
// Running

type Res = { code: number; out: Buffer; err: string; ms: number };

async function run(bin: string, argv: string[], extra: Record<string, string>, stdin = "ignore"): Promise<Res> {
  const env: Record<string, string> = { ...(process.env as Record<string, string>), NO_COLOR: "1", GH_PROMPT_DISABLED: "1", ...extra };
  for (const k of ["GH_FORCE_TTY", "CLICOLOR_FORCE", "GH_HOST", "GH_REPO", "GH_LIVE_DISABLE", "GH_LIVE_FAST"]) delete env[k];
  const t0 = performance.now();
  const p = spawn([bin, ...argv], { env, stdout: "pipe", stderr: "pipe", stdin: stdin as "ignore", cwd: "/" });
  const [out, err] = await Promise.all([new Response(p.stdout).arrayBuffer(), new Response(p.stderr).text()]);
  const code = await p.exited;
  return { code, out: Buffer.from(out), err, ms: performance.now() - t0 };
}

const gh = (argv: string[]) => run(GH, argv, { GH_LIVE_ACTIVE: "1" });
// GH_LIVE_NOW is the wall clock at spawn (whole seconds): real gh reads its own clock, so a pinned start-of-run
// value would make the elapsed column of a run that is still going differ for no reason. GH_LIVE_NOW=... in the
// environment of this script pins it for everything instead.
const live = (argv: string[]) =>
  run(GH_LIVE, argv, { GH_LIVE_EXPERIMENTAL: "1", GH_LIVE_TRACE: "1", GH_LIVE_NOW: process.env.GH_LIVE_NOW ?? String(Math.floor(Date.now() / 1000)), GH_LIVE_REAL_GH: GH });
// The elapsed column of a run that is still going is `now - started` on each side's own clock, and gh reads its
// clock at its own instant: two processes started a second apart cannot agree to the second. Only that column of
// those rows (status queued, in_progress, waiting, pending, requested) is compared within 3 seconds.
const RUNNING = new Set(["queued", "in_progress", "waiting", "pending", "requested"]);
const toSecs = (d: string) => (/^(?:(\d+)h)?(?:(\d+)m)?(?:(\d+)s)$/.exec(d) ?? []).slice(1).reduce((a, x, i) => a + Number(x ?? 0) * [3600, 60, 1][i], 0);
function normRunning(out: Buffer, ref: Buffer): string {
  const a = out.toString("utf8").split("\n"), r = ref.toString("utf8").split("\n");
  return a.map((line, i) => {
    const f = line.split("\t"), g = (r[i] ?? "").split("\t");
    if (f.length === 9 && g.length === 9 && RUNNING.has(f[0]) && f[0] === g[0] && Math.abs(toSecs(f[7]) - toSecs(g[7])) <= 3) f[7] = g[7];
    return f.join("\t");
  }).join("\n");
}
const sameOut = (a: Res, b: Res, runList: boolean) => a.code === b.code && (a.out.equals(b.out) || (runList && normRunning(a.out, b.out) === b.out.toString("utf8")));
const servedBy = (r: Res) => /route=serve/.test(r.err);
const reasonOf = (r: Res) => /route=exec reason=(\S+)/.exec(r.err)?.[1] ?? "?";

type Verdict = {
  c: Case;
  status: "ok" | "mismatch" | "passthrough" | "drift";
  note: string;
  gh1?: Res;
  l1?: Res;
};

async function check(c: Case): Promise<Verdict> {
  const runList = c.argv[0] === "run" && c.argv[1] === "list" && !c.argv.includes("--json");
  const same = (a: Res, b: Res) => sameOut(a, b, runList);
  // two rounds, each a pair, to tell a live change on GitHub from a real mismatch
  const g1 = await gh(c.argv);
  const l1 = await live(c.argv);
  const g2 = await gh(c.argv);
  const l2 = await live(c.argv);
  const drift = !same(g1, g2);
  if (!servedBy(l1) || !servedBy(l2)) {
    const why = servedBy(l1) ? reasonOf(l2) : reasonOf(l1);
    return { c, status: "passthrough", note: `route=exec reason=${why}`, gh1: g1, l1 };
  }
  const gOk = (l: Res) => same(l, g1) || same(l, g2);
  if (gOk(l1) && gOk(l2)) return { c, status: drift ? "drift" : "ok", note: drift ? "gh differs between its own two runs (live change); gh-live matched one of them" : "", gh1: g1, l1 };
  if (drift || !same(l1, g1)) {
    // gh itself moved (or the data did between the pairs): up to three more pairs, each judged on its own
    for (let k = 0; k < 3; k++) {
      const g3 = await gh(c.argv);
      const l3 = await live(c.argv);
      const g4 = await gh(c.argv);
      if (same(l3, g3) || same(l3, g4)) return { c, status: "drift", note: "retry matched", gh1: g3, l1: l3 };
    }
  }
  return { c, status: "mismatch", note: `gh code ${g1.code} vs gh-live ${l1.code}; stdout ${g1.out.length}B vs ${l1.out.length}B`, gh1: g1, l1 };
}

async function pool<T, R>(items: T[], n: number, fn: (t: T) => Promise<R>): Promise<R[]> {
  const out: R[] = new Array(items.length);
  let i = 0;
  await Promise.all(Array.from({ length: n }, async () => {
    while (i < items.length) {
      const k = i++;
      out[k] = await fn(items[k]);
    }
  }));
  return out;
}

function firstDiff(a: Buffer, b: Buffer): string {
  const sa = a.toString("utf8").split("\n");
  const sb = b.toString("utf8").split("\n");
  for (let i = 0; i < Math.max(sa.length, sb.length); i++) {
    if (sa[i] !== sb[i]) return `line ${i + 1}\n  gh:      ${JSON.stringify(sa[i])?.slice(0, 400)}\n  gh-live: ${JSON.stringify(sb[i])?.slice(0, 400)}`;
  }
  return "(no line diff)";
}

// ---------------------------------------------------------------------------------------------------------------
// Timing (median of 5)

const TIMING: [string, string[]][] = [
  ["pr list", ["pr", "list", "-R", AY]],
  ["pr list --json", ["pr", "list", "-R", AY, "--json", "number,title,state,labels,author"]],
  ["issue list", ["issue", "list", "-R", AY]],
  ["issue list --json", ["issue", "list", "-R", AY, "--json", "number,title,state,labels,author"]],
  ["run list", ["run", "list", "-R", LIAGENT]],
  ["run list --json", ["run", "list", "-R", LIAGENT, "--json", "databaseId,status,conclusion,workflowName"]],
  ["pr view --json", ["pr", "view", "686", "-R", AY, "--json", "number,title,state,labels,author,statusCheckRollup"]],
  ["issue view --json", ["issue", "view", "603", "-R", AY, "--json", "number,title,state,labels,author"]],
  ["run view --json", ["run", "view", "47321558996", "-R", LIAGENT, "--json", "databaseId,status,conclusion,jobs"]],
  ["pr view", ["pr", "view", "686", "-R", AY]],
  ["issue view", ["issue", "view", "603", "-R", AY]],
  ["pr checks", ["pr", "checks", "686", "-R", AY]],
  ["pr checks --json", ["pr", "checks", "686", "-R", AY, "--json", "name,bucket,state,link"]],
  ["pr checks (many)", ["pr", "checks", "31760", "-R", "astral-sh/ruff"]],
  ["run view", ["run", "view", "47321558996", "-R", LIAGENT]],
  ["run view -v", ["run", "view", "44997860815", "-R", LIAGENT, "-v"]],
  ["run view (failed)", ["run", "view", "44997860815", "-R", LIAGENT, "--exit-status"]],
  ["run watch (done)", ["run", "watch", "47321558996", "-R", LIAGENT]],
  ["pr checks --watch", ["pr", "checks", "--watch", "686", "-R", AY]],
];

async function timing() {
  const med = (xs: number[]) => xs.slice().sort((a, b) => a - b)[Math.floor(xs.length / 2)];
  console.log("command".padEnd(20), "gh (ms)".padStart(9), "gh-live (ms)".padStart(13), "speedup".padStart(8));
  const sel = process.argv.includes("--only") ? process.argv[process.argv.indexOf("--only") + 1].split(",") : null;
  for (const [name, argv] of TIMING) {
    if (sel && !sel.some((x) => name.startsWith(x))) continue;
    await gh(argv);
    await live(argv); // warm connections / dns
    const a: number[] = [], b: number[] = [];
    for (let i = 0; i < 5; i++) {
      a.push((await gh(argv)).ms);
      const l = await live(argv);
      if (!servedBy(l)) console.error(`  note: ${name} was not served (${reasonOf(l)})`);
      b.push(l.ms);
    }
    const [ma, mb] = [med(a), med(b)];
    console.log(name.padEnd(20), ma.toFixed(0).padStart(9), mb.toFixed(0).padStart(13), (ma / mb).toFixed(2).padStart(7) + "x");
  }
}

// ---------------------------------------------------------------------------------------------------------------
// Main

async function main() {
  const args = process.argv.slice(2);
  if (args.includes("--timing")) return timing();
  const only = args.includes("--feature") ? args[args.indexOf("--feature") + 1] : undefined;
  const verbose = args.includes("--verbose");
  const conc = Number(args.includes("--jobs") ? args[args.indexOf("--jobs") + 1] : 4);
  const list = cases.filter((c) => !only || c.feature === only);
  console.log(`gh: ${GH}\ngh-live: ${GH_LIVE}\nGH_LIVE_NOW=${NOW}  cases=${list.length}\n`);
  const verdicts = await pool(list, conc, check);
  const feats = [...new Set(list.map((c) => c.feature))];
  const failures: Verdict[] = [];
  console.log("feature".padEnd(16), "cases".padStart(6), "served-ok".padStart(10), "(drift)".padStart(8), "mismatch".padStart(9), "passthru".padStart(9), "  result   exit codes of served cases");
  for (const f of feats) {
    const vs = verdicts.filter((v) => v.c.feature === f);
    const n = (s: Verdict["status"]) => vs.filter((v) => v.status === s).length;
    const served = n("ok") + n("drift");
    const mism = n("mismatch");
    failures.push(...vs.filter((v) => v.status === "mismatch"));
    const result = mism > 0 ? "FAIL" : served >= 20 ? "GREEN" : `only ${served} served`;
    const codes = new Map<number, number>();
    for (const v of vs.filter((v) => v.status === "ok" || v.status === "drift")) codes.set(v.gh1!.code, (codes.get(v.gh1!.code) ?? 0) + 1);
    const codeStr = [...codes].sort((a, b) => a[0] - b[0]).map(([c, k]) => `${c}:${k}`).join(" ");
    console.log(f.padEnd(16), String(vs.length).padStart(6), String(served).padStart(10), String(n("drift")).padStart(8), String(mism).padStart(9), String(n("passthrough")).padStart(9), "  " + result.padEnd(8), codeStr);
  }
  for (const v of verdicts.filter((v) => v.status === "passthrough")) console.log(`PASSTHRU ${v.c.feature} :: ${v.c.argv.join(" ")} :: ${v.note}`);
  if (verbose) for (const v of verdicts.filter((v) => v.status === "drift")) console.log(`DRIFT ${v.c.feature} :: ${v.c.argv.join(" ")}`);
  for (const v of failures) {
    console.log(`\nMISMATCH ${v.c.feature} :: ${v.c.argv.join(" ")}\n  ${v.note}\n  ${firstDiff(v.gh1!.out, v.l1!.out)}`);
  }
  const outDir = join(process.env.TMPDIR ?? "/tmp", "gh-live-parity");
  mkdirSync(outDir, { recursive: true });
  writeFileSync(join(outDir, "last.json"), JSON.stringify(verdicts.map((v) => ({ feature: v.c.feature, argv: v.c.argv, status: v.status, note: v.note })), null, 1));
  process.exit(failures.length ? 1 : 0);
}

main();
