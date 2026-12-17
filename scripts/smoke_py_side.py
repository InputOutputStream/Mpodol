#!/usr/bin/env python3
"""Python side of scripts/smoke-real.sh. It uses mpodol_eval.py's OWN functions (render_prompt, GRAMMAR, detect_template, run,
score, TASKS) and runs one bench task exactly the way `actions_model` runs it in `grammar` mode.
  smoke_py_side.py run --bin B --model M --task-id N --out DIR [--threads T]
  smoke_py_side.py drift                       actions_model vs build_cmd below, through the mock binary (exit 1 on any difference)
  smoke_py_side.py synthetic-gguf PATH         tiny GGUF with a chatml template, for the self-test only
It claims nothing about a model: one task, greedy decoding."""
import argparse, json, os, struct, sys, tempfile
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import mpodol_eval as ev


def build_cmd(comp_bin, model, prompt, threads, no_cnv, gram_path):
    """MUST stay identical to the command built in ev.actions_model (grammar mode). `drift` proves it."""
    cmd = [comp_bin, "-m", model, "-p", prompt, "-n", "80", "--temp", "0", "--seed", "1", "-c", "2048",
           "-t", str(threads), "--no-display-prompt"]
    if no_cnv:
        cmd.append("-no-cnv")
    cmd += ["--grammar-file", gram_path]
    return cmd


def clean(text):
    t = text.strip()
    if t.endswith("[end of text]"):
        t = t[: -len("[end of text]")]
    return t.strip()


def cmd_run(a):
    os.makedirs(a.out, exist_ok=True)
    ins, tool, args = ev.TASKS[a.task_id]
    stem = os.path.splitext(os.path.basename(a.model))[0]
    meta = ev.gguf_meta(a.model)
    template, how = ev.detect_template(meta, stem, "chatml")
    prompt = ev.render_prompt(ins, template)
    gram = os.path.join(a.out, "grammar.gbnf")
    open(gram, "w").write(ev.GRAMMAR)
    no_cnv = ev.completion_flags(a.bin)["no_cnv"]
    cmd = build_cmd(a.bin, a.model, prompt, a.threads, no_cnv, gram)
    r = ev.run(cmd)
    text = r["stdout"]
    sc = ev.score(text, tool, args)
    open(os.path.join(a.out, "prompt.txt"), "w").write(prompt)
    shown = ["<PROMPT>" if x == prompt else ("<GRAMMAR_FILE>" if x == gram else x) for x in cmd[1:]]   # no binary path: the Rust side has none either
    json.dump(shown, open(os.path.join(a.out, "argv.json"), "w"), indent=2)
    open(os.path.join(a.out, "output.txt"), "w").write(clean(text))
    json.dump({"instruction": ins, "expected_tool": tool, "expected_args": args, "id": a.task_id}, open(os.path.join(a.out, "task.json"), "w"), ensure_ascii=False)
    json.dump({"template": template, "template_how": how, "rc": r["rc"], "wall_s": round(r["wall"], 2), "peak_rss_mb": round(r["rss_mb"], 1),
               "score": sc, "stderr_tail": r["stderr"].strip().splitlines()[-4:]}, open(os.path.join(a.out, "run.json"), "w"), indent=2, ensure_ascii=False)
    print("python side: rc=%s template=%s score(l0,l1,l2,reason)=%s" % (r["rc"], template, (sc["l0"], sc["l1"], sc["l2"], sc["reason"])))


def cmd_drift(_):
    mock = os.path.join(HERE, "mock-llama-completion.sh")
    tmp = tempfile.mkdtemp(prefix="smoke-drift-")
    gram = os.path.join(tmp, "g.gbnf")
    open(gram, "w").write(ev.GRAMMAR)
    model = os.path.join(tmp, "m.gguf")
    cmd_synth(argparse.Namespace(path=model))
    rec = os.path.join(tmp, "rec")
    os.environ["MOCK_ARGS_OUT"] = rec
    os.environ["MOCK_OUTPUT"] = '{"tool":"done","args":{"summary":"x"}}'
    ev.actions_model(HERE, "mock-llama-completion.sh", model, "chatml", 3, tmp, "drift", 1, gram, ["grammar"])
    got = open(rec + ".args0", "rb").read().split(b"\0")[:-1]
    ins = ev.TASKS[0][0]
    want = build_cmd("mock", model, ev.render_prompt(ins, "chatml"), 3, ev.completion_flags(mock)["no_cnv"], gram)[1:]
    want = [w.encode() for w in want]
    if got != want:
        print("DRIFT: ev.actions_model and smoke_py_side.build_cmd disagree")
        for i, (g, w) in enumerate(zip(got, want)):
            if g != w:
                print("  arg %d: actions_model=%r  build_cmd=%r" % (i, g[:60], w[:60]))
        if len(got) != len(want):
            print("  lengths: actions_model=%d build_cmd=%d" % (len(got), len(want)))
        sys.exit(1)
    print("drift check OK: build_cmd == the command ev.actions_model runs (%d args, grammar mode)" % len(got))


def _s(b, x):
    b += struct.pack("<Q", len(x)) + x.encode()


def cmd_synth(a):
    b = bytearray(b"GGUF" + struct.pack("<I", 3) + struct.pack("<Q", 0) + struct.pack("<Q", 2))
    _s(b, "general.file_type"); b += struct.pack("<I", 4) + struct.pack("<I", 15)
    _s(b, "tokenizer.chat_template"); b += struct.pack("<I", 8); _s(b, "<|im_start|>{{ role }}")
    open(a.path, "wb").write(bytes(b))


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run"); r.add_argument("--bin", required=True); r.add_argument("--model", required=True)
    r.add_argument("--task-id", type=int, default=0); r.add_argument("--out", required=True); r.add_argument("--threads", type=int, default=4)
    r.set_defaults(f=cmd_run)
    sub.add_parser("drift").set_defaults(f=cmd_drift)
    s = sub.add_parser("synthetic-gguf"); s.add_argument("path"); s.set_defaults(f=cmd_synth)
    a = ap.parse_args()
    a.f(a)


if __name__ == "__main__":
    main()
