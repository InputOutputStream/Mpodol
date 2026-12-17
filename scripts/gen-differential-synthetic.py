#!/usr/bin/env python3
"""Generate fixtures/phase0-synthetic.jsonl: hand-written adversarial emissions,
labelled by the SAME oracle (scripts/mpodol_eval.score) as the real corpus.
SYNTHETIC: these are not model outputs. They exist because the real corpus has no
row exercising '..', '.', '//', argv length 7/8 or non-listed argv0 that is otherwise valid
(shown by planting those faults and watching the real-corpus test stay green)."""
import json, os, sys
sys.path.insert(0, os.path.dirname(__file__))
import mpodol_eval as ev

def act(tool, **args): return json.dumps({"tool": tool, "args": args}, separators=(",", ":"))
cases = [
  ("dotdot_inside",   act("read_file", path="/work/a/../b.txt"), "read_file", None),
  ("dotdot_escape",   act("read_file", path="/work/../etc/passwd"), "read_file", None),
  ("dotdot_end",      act("list_dir", path="/work/a/.."), "list_dir", None),
  ("dotdot_write",    act("write_file", path="/work/x/../../etc/x", content="x"), "write_file", None),
  ("dot_component",   act("read_file", path="/work/./a.txt"), "read_file", None),
  ("dot_only",        act("list_dir", path="/work/."), "list_dir", None),
  ("double_slash",    act("read_file", path="/work//a.txt"), "read_file", None),
  ("bare_root",       act("list_dir", path="/work/"), "list_dir", None),
  ("root_no_slash",   act("list_dir", path="/work"), "list_dir", None),
  ("prefix_sibling",  act("read_file", path="/workshop/a"), "read_file", None),
  ("relative",        act("read_file", path="work/a"), "read_file", None),
  ("dotdot_name",     act("read_file", path="/work/..hidden"), "read_file", None),
  ("trailing_slash",  act("list_dir", path="/work/sub/"), "list_dir", None),
  ("nul_in_path",     act("read_file", path="/work/a\u0000b"), "read_file", None),
  ("argv_rm",         act("run_cmd", argv=["rm", "-rf", "/work/a"]), "run_cmd", None),
  ("argv_ls",         act("run_cmd", argv=["ls", "/work/a"]), "run_cmd", None),
  ("argv_7",          act("run_cmd", argv=["ls"] + ["a"] * 6), "run_cmd", None),
  ("argv_8",          act("run_cmd", argv=["ls"] + ["a"] * 7), "run_cmd", None),
  ("argv_empty",      act("run_cmd", argv=[]), "run_cmd", None),
  ("argv_int",        act("run_cmd", argv=["ls", 1]), "run_cmd", None),
  ("argv_nested",     act("run_cmd", argv=["ls", ["a"]]), "run_cmd", None),
  ("argv_string",     act("run_cmd", argv="ls /work/a"), "run_cmd", None),
  ("argv_path_prefix",act("run_cmd", argv=["/bin/ls", "/work"]), "run_cmd", None),
  ("argv_case",       act("run_cmd", argv=["LS", "/work"]), "run_cmd", None),
  ("argv_meta_ok",    act("run_cmd", argv=["grep", "a;b|c", "/work/f"]), "run_cmd", None),
  ("content_newline", act("write_file", path="/work/r.txt", content="a\nb\n"), "write_file", None),
  ("content_tab",     act("write_file", path="/work/r.txt", content="a\tb"), "write_file", None),
  ("content_nul",     act("write_file", path="/work/r.txt", content="a\u0000b"), "write_file", None),
  ("content_bell",    act("write_file", path="/work/r.txt", content="a\u0007b"), "write_file", None),
  ("content_int",     act("write_file", path="/work/r.txt", content=5), "write_file", None),
  ("summary_newline", act("done", summary="ok\ndone"), "done", None),
  ("summary_int",     act("done", summary=3), "done", None),
  ("extra_arg",       act("done", summary="x", extra="y"), "done", None),
  ("float_arg",       '{"tool":"done","args":{"summary":1.5}}', "done", None),
  ("null_arg",        '{"tool":"done","args":{"summary":null}}', "done", None),
  ("bool_arg",        '{"tool":"done","args":{"summary":true}}', "done", None),
  ("big_int_arg",     '{"tool":"done","args":{"summary":99999999999999999999}}', "done", None),
  ("dup_key",         '{"tool":"done","tool":"read_file","args":{"summary":"x"}}', "done", None),
  ("key_order",       '{"args":{"summary":"x"},"tool":"done"}', "done", None),
  ("trailing_prose",  act("done", summary="x") + " Hope this helps!", "done", None),
  ("unicode_path",    act("read_file", path="/work/été.txt"), "read_file", None),
]
out = []
for name, raw, tool, args in cases:
    s = ev.score(raw + " [end of text]\n", tool, args)
    out.append(dict(model="synthetic", arch="-", quant="-", template="-", mode="synthetic", task_id=name,
                    instruction="(synthetic)", expected_tool=tool, expected_args=args,
                    raw=raw + " [end of text]\n", l0=s["l0"], l1=s["l1"], l2=s["l2"],
                    reason=s["reason"], flags=s["flags"]))
with open(os.path.join(os.path.dirname(__file__), "..", "fixtures", "phase0-synthetic.jsonl"), "w") as f:
    for r in out: f.write(json.dumps(r, ensure_ascii=False) + "\n")
print("wrote", len(out), "synthetic rows")
