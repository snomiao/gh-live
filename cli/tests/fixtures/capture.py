#!/usr/bin/env python3
"""Record one read-only gh run as a fixture for the pr/issue command tests (cli/src/cmd/prissue_tests.rs).

usage: capture.py DIR CASE -- <gh arguments>
  e.g. capture.py cli/tests/fixtures/pr pr_list_otoji -- pr list -R snomiao/otoji

It runs `gh <arguments>` with GH_DEBUG=api (stdout into a pipe, no colors) and writes
  DIR/CASE.out   gh's stdout, byte for byte
  DIR/CASE.json  {"args": [...], "requests": [{"op", "variables", "query", "response"}, ...]}
where `query` has its white space removed and `response` is the body gh received. Headers are never recorded
(the Authorization header is masked by gh anyway). Only use it on read-only commands and on repositories whose
data may be committed. gh skips the body of responses over 100000 bytes; use a smaller --limit then.
"""
import json
import os
import re
import subprocess
import sys

outdir, case = sys.argv[1], sys.argv[2]
args = sys.argv[4:]
env = dict(os.environ, GH_DEBUG="api", NO_COLOR="1", GH_PROMPT_DISABLED="1")
for k in ("GH_FORCE_TTY", "CLICOLOR_FORCE"):
    env.pop(k, None)
p = subprocess.run(["gh"] + args, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
lines = p.stderr.decode("utf-8", "replace").split("\n")

reqs = []
cur = None
i = 0
while i < len(lines):
    line = lines[i]
    if line.startswith("* Request at"):
        cur = {"op": None, "variables": None, "query": "", "response": None}
        reqs.append(cur)
    elif cur is not None and line.startswith("GraphQL query:"):
        j = i + 1
        q = []
        while j < len(lines) and not lines[j].startswith("GraphQL variables:"):
            q.append(lines[j])
            j += 1
        cur["query"] = re.sub(r"\s+", "", "\n".join(q))
        m = re.search(r"query\s+(\w+)", "\n".join(q))
        cur["op"] = m.group(1) if m else None
        i = j - 1
    elif cur is not None and line.startswith("GraphQL variables:"):
        cur["variables"] = json.loads(line[len("GraphQL variables:"):].strip() or "null")
    elif cur is not None and line.startswith("< HTTP"):
        j = i + 1
        while j < len(lines) and lines[j].startswith("<"):
            j += 1
        body = []
        while j < len(lines) and not lines[j].startswith("* Request took"):
            body.append(lines[j])
            j += 1
        text = "\n".join(body).strip()
        if "body is too long" in text:
            sys.exit(f"{case}: gh skipped a response body over 100000 bytes; use a smaller --limit")
        cur["response"] = json.loads(text) if text else None
        i = j - 1
    i += 1

os.makedirs(outdir, exist_ok=True)
with open(os.path.join(outdir, case + ".json"), "w") as f:
    json.dump({"args": args, "requests": reqs}, f, ensure_ascii=False, separators=(",", ":"))
    f.write("\n")
with open(os.path.join(outdir, case + ".out"), "wb") as f:
    f.write(p.stdout)
print(f"{case}: exit={p.returncode} stdout={len(p.stdout)}B requests={len(reqs)}")
