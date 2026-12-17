#!/usr/bin/env python3
"""Regenerate the oracle labels (l0,l1,l2,reason,flags) of fixtures/phase0-real-outputs.jsonl from the stored
`raw` outputs, using scripts/mpodol_eval.score(). `raw`, `instruction`, expected_* are never touched, so this is the
precise generator for the attempt_0004 modification of that file (oracle l0 now refuses text after the object).
  rescore-fixtures.py          rewrite the file in place (idempotent)
  rescore-fixtures.py --check  exit 1 and list rows whose stored labels differ from a fresh score"""
import json, os, sys
here = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, here)
import mpodol_eval as ev
path = sys.argv[2] if len(sys.argv) > 2 else os.path.join(here, "..", "fixtures", "phase0-real-outputs.jsonl")
rows = [json.loads(l) for l in open(path)]
stale, out = [], []
for r in rows:
    s = ev.score(r["raw"], r["expected_tool"], r["expected_args"])
    n = dict(r)
    for k in ("l0", "l1", "l2", "reason", "flags"):
        n[k] = s[k]
    if any(n[k] != r[k] for k in ("l0", "l1", "l2", "reason", "flags")):
        stale.append((r["model"], r["mode"], r["task_id"], r["reason"], "->", n["reason"]))
    out.append(n)
if "--check" in sys.argv[1:2]:
    for x in stale[:20]: print("STALE", *x)
    print("rows:", len(rows), "stale:", len(stale))
    sys.exit(1 if stale else 0)
with open(path, "w") as f:
    for n in out: f.write(json.dumps(n, ensure_ascii=False) + "\n")
print("rows:", len(rows), "relabelled:", len(stale))
