#!/usr/bin/env python3
"""Capture the `run list`, `run view`, `run watch` and `pr checks` fixtures (lane E) from real gh 2.102.0.

Read-only: it only runs `gh api` GETs, `gh api graphql` queries and `gh run|pr view|list|checks`. For each case it
records the REST/GraphQL bodies gh-live asks for (pruned to the fields the commands read, so no emails or avatar
URLs are kept) and the exact bytes real gh prints for the same data. The recording is repeated until two captures
of the live data agree, so a golden never mixes two states of a running workflow.

    python3 -I capture_runchecks.py run snomiao/otoji 48750584739
    python3 -I capture_runchecks.py list snomiao/otoji L20 -- -L 20
    python3 -I capture_runchecks.py checks snomiao/otoji 166

Output goes to ./run/<name>/ and ./checks/<name>/ next to this file. The token is never written: the script checks
every file it writes for the value of `gh auth token` and for token prefixes, and aborts if it finds one.
"""
import json
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))

PR_FOR_RUN = (
    "query PullRequestForRun($owner: String!, $repo: String!, $headRefName: String!) {repository(owner: $owner, name: $repo) "
    "{pullRequests(headRefName: $headRefName, first: 1, orderBy: { field: CREATED_AT, direction: DESC }) "
    "{nodes {number,headRepository {owner {login},name}}}}}"
)

CHECKS_QUERY = (
    "query PullRequestStatusChecks($owner: String!, $repo: String!, $number: Int!, $endCursor: String) {"
    "repository(owner: $owner, name: $repo) {pullRequest(number: $number) {headRefName,"
    "statusCheckRollup: commits(last: 1) {nodes {commit {statusCheckRollup {contexts(first:100,after:$endCursor) {"
    "nodes {__typename...on StatusContext {context,state,targetUrl,createdAt,description},"
    "...on CheckRun {name,checkSuite{workflowRun{event,workflow{name}}},status,conclusion,startedAt,completedAt,detailsUrl}},"
    "pageInfo{hasNextPage,endCursor}}}}}}}}}"
)

RUN_FIELDS = "attempt,conclusion,createdAt,databaseId,displayTitle,event,headBranch,headSha,name,number,startedAt,status,updatedAt,url,workflowDatabaseId,workflowName"
CHECK_FIELDS = "bucket,completedAt,description,event,link,name,startedAt,state,workflow"

_token = None


def gh(args, check=True):
    p = subprocess.run(["gh"] + args, capture_output=True, text=True)
    if check and p.returncode != 0:
        sys.exit("gh %s failed (%d): %s" % (" ".join(args[:3]), p.returncode, p.stderr.strip()[:300]))
    return p


def api(path):
    p = gh(["api", path], check=False)
    if p.returncode != 0:
        # gh api prints the HTTP status in its error: keep only the code
        for code in (403, 404, 410, 422):
            if str(code) in p.stderr:
                return {"__error": code}
        sys.exit("gh api %s failed: %s" % (path, p.stderr.strip()[:200]))
    return json.loads(p.stdout)


def graphql(query, **variables):
    args = ["api", "graphql", "-f", "query=" + query]
    for k, v in variables.items():
        args += ["-F" if isinstance(v, int) else "-f", "%s=%s" % (k, v)]
    return json.loads(gh(args).stdout)["data"]


def prune(obj, keep):
    return {k: obj.get(k) for k in keep if k in obj}


def prune_run(r):
    out = prune(r, ["id", "name", "display_title", "head_branch", "head_sha", "run_number", "run_attempt", "event", "status",
                    "conclusion", "workflow_id", "html_url", "created_at", "updated_at", "run_started_at"])
    hc = r.get("head_commit")
    out["head_commit"] = {"message": hc.get("message", "").split("\n")[0]} if isinstance(hc, dict) else None
    hr = r.get("head_repository")
    out["head_repository"] = {"name": hr["name"], "owner": {"login": hr["owner"]["login"]}} if isinstance(hr, dict) else None
    return out


def prune_job(j):
    out = prune(j, ["id", "name", "status", "conclusion", "started_at", "completed_at", "html_url", "run_id"])
    out["steps"] = [prune(s, ["name", "status", "conclusion", "number", "started_at", "completed_at"]) for s in (j.get("steps") or [])]
    return out


def token_guard(paths):
    global _token
    if _token is None:
        _token = gh(["auth", "token"]).stdout.strip()
    for path in paths:
        with open(path, encoding="utf-8") as f:
            text = f.read()
        if (_token and _token in text) or "ghp_" in text or "github_pat_" in text or "gho_" in text:
            os.remove(path)
            sys.exit("a token-like string was about to be written to %s; aborted" % path)


def write(dirpath, name, text, written):
    os.makedirs(dirpath, exist_ok=True)
    path = os.path.join(dirpath, name)
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)
    written.append(path)


def run_state(repo, rid):
    """Everything gh-live fetches for `run view <rid>` (text mode), pruned."""
    owner, name = repo.split("/")
    rest = {}
    run_path = "repos/%s/actions/runs/%s?exclude_pull_requests=true" % (repo, rid)
    run = api(run_path)
    rest[run_path] = prune_run(run)
    jobs_path = "repos/%s/actions/runs/%s/jobs?per_page=100" % (repo, rid)
    jobs = api(jobs_path)
    if jobs.get("total_count", 0) > 100:
        sys.exit("more than 100 jobs: pick another run")
    rest[jobs_path] = {"total_count": jobs["total_count"], "jobs": [prune_job(j) for j in jobs["jobs"]]}
    art_path = "repos/%s/actions/runs/%s/artifacts?per_page=100" % (repo, rid)
    arts = api(art_path)
    rest[art_path] = {"total_count": arts["total_count"], "artifacts": [prune(a, ["name", "expired", "size_in_bytes"]) for a in arts["artifacts"]]}
    wf_path = "repos/%s/actions/workflows/%s" % (repo, run["workflow_id"])
    wf = api(wf_path)
    rest[wf_path] = prune(wf, ["id", "name"])
    for j in jobs["jobs"]:
        ap = "repos/%s/check-runs/%s/annotations" % (repo, j["id"])
        a = api(ap)
        rest[ap] = a if isinstance(a, dict) else [prune(x, ["message", "path", "annotation_level", "start_line"]) for x in a]
    data = graphql(PR_FOR_RUN, owner=owner, repo=name, headRefName=run["head_branch"])
    return {"repo": repo, "id": str(rid), "rest": rest, "graphql": {"PullRequestForRun": data}}


def capture_run(repo, rid, label):
    dirpath = os.path.join(HERE, "run", label)
    for attempt in range(5):
        before = run_state(repo, rid)
        now = int(time.time())
        goldens = {}
        goldens["view.txt"] = gh(["run", "view", str(rid), "-R", repo], check=False)
        goldens["view_v.txt"] = gh(["run", "view", str(rid), "-R", repo, "-v"], check=False)
        goldens["view_exit.txt"] = gh(["run", "view", str(rid), "-R", repo, "--exit-status"], check=False)
        goldens["view.json"] = gh(["run", "view", str(rid), "-R", repo, "--json", RUN_FIELDS + ",jobs"], check=False)
        goldens["view_jobs.json"] = gh(["run", "view", str(rid), "-R", repo, "--json", "jobs,status,conclusion"], check=False)
        after = run_state(repo, rid)
        if before == after:
            break
        time.sleep(1)
    else:
        sys.exit("run %s kept changing" % rid)
    written = []
    write(dirpath, "api.json", json.dumps(before, indent=1, sort_keys=True) + "\n", written)
    write(dirpath, "now", "%d\n" % now, written)
    for name, p in goldens.items():
        write(dirpath, name, p.stdout, written)
        if name == "view_exit.txt":
            write(dirpath, "view_exit.rc", "%d\n" % p.returncode, written)
    token_guard(written)
    print("run %s -> %s (%s)" % (rid, dirpath, before["rest"][[k for k in before["rest"] if k.startswith("repos/%s/actions/runs/%s?" % (repo, rid))][0]]["status"]))


def list_state(repo, query, wf_ids_needed=True):
    rest = {}
    runs_path = "repos/%s/actions/runs?%s" % (repo, query)
    runs = api(runs_path)
    rest[runs_path] = {"total_count": runs["total_count"], "workflow_runs": [prune_run(r) for r in runs["workflow_runs"]]}
    wf_path = "repos/%s/actions/workflows?per_page=100" % repo
    wfs = api(wf_path)
    rest[wf_path] = {"total_count": wfs["total_count"], "workflows": [prune(w, ["id", "name"]) for w in wfs["workflows"]]}
    known = {w["id"] for w in wfs["workflows"]}
    for r in runs["workflow_runs"]:
        if r["workflow_id"] not in known and r["workflow_id"] not in [int(k.rsplit("/", 1)[1]) for k in rest if "/actions/workflows/" in k and "?" not in k]:
            p = "repos/%s/actions/workflows/%s" % (repo, r["workflow_id"])
            w = api(p)
            rest[p] = w if "__error" in w else prune(w, ["id", "name"])
    return {"repo": repo, "rest": rest}


def capture_list(repo, label, query, gh_args):
    dirpath = os.path.join(HERE, "run", "list-" + label)
    for attempt in range(5):
        before = list_state(repo, query)
        now = int(time.time())
        text = gh(["run", "list", "-R", repo] + gh_args, check=False)
        js = gh(["run", "list", "-R", repo] + gh_args + ["--json", RUN_FIELDS], check=False)
        js_some = gh(["run", "list", "-R", repo] + gh_args + ["--json", "databaseId,status,conclusion,workflowName"], check=False)
        after = list_state(repo, query)
        if before == after:
            break
        time.sleep(1)
    else:
        sys.exit("list kept changing")
    written = []
    write(dirpath, "api.json", json.dumps(before, indent=1, sort_keys=True) + "\n", written)
    write(dirpath, "now", "%d\n" % now, written)
    write(dirpath, "args", json.dumps(gh_args) + "\n", written)
    write(dirpath, "list.txt", text.stdout, written)
    write(dirpath, "list.rc", "%d\n" % text.returncode, written)
    write(dirpath, "list.json", js.stdout, written)
    write(dirpath, "list_some.json", js_some.stdout, written)
    token_guard(written)
    print("list %s -> %s" % (label, dirpath))


def checks_state(repo, number):
    owner, name = repo.split("/")
    pages = []
    cursor = None
    while True:
        vars_ = {"owner": owner, "repo": name, "number": number}
        if cursor:
            vars_["endCursor"] = cursor
        data = graphql(CHECKS_QUERY, **vars_)
        pages.append(data)
        info = data["repository"]["pullRequest"]["statusCheckRollup"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]["pageInfo"]
        if not info["hasNextPage"]:
            break
        cursor = info["endCursor"]
    return {"repo": repo, "number": number, "pages": pages}


def capture_checks(repo, number, label):
    dirpath = os.path.join(HERE, "checks", label)
    for attempt in range(8):
        before = checks_state(repo, number)
        now = int(time.time())
        g = {}
        g["checks.txt"] = gh(["pr", "checks", str(number), "-R", repo], check=False)
        g["checks.json"] = gh(["pr", "checks", str(number), "-R", repo, "--json", CHECK_FIELDS], check=False)
        g["checks_some.json"] = gh(["pr", "checks", str(number), "-R", repo, "--json", "name,bucket,state"], check=False)
        after = checks_state(repo, number)
        if before == after:
            break
        time.sleep(1)
    else:
        sys.exit("checks kept changing")
    written = []
    write(dirpath, "api.json", json.dumps(before, indent=1, sort_keys=True) + "\n", written)
    write(dirpath, "now", "%d\n" % now, written)
    for name, p in g.items():
        write(dirpath, name, p.stdout, written)
        if name == "checks.txt":
            write(dirpath, "checks.rc", "%d\n" % p.returncode, written)
    token_guard(written)
    print("checks %s#%s -> %s (rc %d)" % (repo, number, dirpath, g["checks.txt"].returncode))


def main(argv):
    kind = argv[0]
    if kind == "run":
        repo, rid = argv[1], argv[2]
        capture_run(repo, rid, argv[3] if len(argv) > 3 else repo.replace("/", "_") + "-" + rid)
    elif kind == "list":
        # list <repo> <label> <query> -- <gh args...>
        sep = argv.index("--")
        capture_list(argv[1], argv[2], argv[3], argv[sep + 1:])
    elif kind == "checks":
        repo, number = argv[1], int(argv[2])
        capture_checks(repo, number, argv[3] if len(argv) > 3 else repo.replace("/", "_") + "-" + str(number))
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main(sys.argv[1:])
