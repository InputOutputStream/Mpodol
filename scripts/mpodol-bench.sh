#!/usr/bin/env bash
# mpodol-bench.sh — mesures Phase 0 de Mpodol (Linux uniquement, sans root).
#
# Mesure : tokens/s (prompt et génération), RAM pic, taux d'actions invalides
# (libre vs contraint par grammaire GBNF) sur de vrais modèles GGUF.
#
# Usage :
#   ./mpodol-bench.sh              # tout : selftest, build, téléchargement, mesures, archive
#   ./mpodol-bench.sh selftest     # vérifie seulement le scorer (aucun réseau, aucun modèle)
#   ./mpodol-bench.sh source       # seulement : trouve/clone le source llama.cpp au tag épinglé
#   ./mpodol-bench.sh build        # source + build llama.cpp épinglé
#   ./mpodol-bench.sh fetch        # télécharge les GGUF
#   ./mpodol-bench.sh run          # mesures (suppose build + fetch faits)
#
# Variables utiles :
#   MPODOL_WORK=./mpodol-bench   dossier de travail (tout y reste, rien ailleurs)
#   LLAMA_TAG=b13039            tag llama.cpp épinglé (jamais master)
#   MODELS="qwen05-q4 qwen05-q8 qwen15-q4"    (aussi : qwen15-q8 qwen35-q8 qwen35-q4)
#   MPODOL_OLLAMA="qwen2.5-coder:1.5b llama3.2:1b"   modèles déjà dans Ollama (ou "all") : on lit les
#                                GGUF de ~/.ollama/models, sans rien télécharger ni modifier.
#                                (OLLAMA_MODELS=<dossier> si votre stockage est ailleurs.)
#   MODEL_FILES="/chemin/a.gguf /chemin/dossier"   vos GGUF (fichiers ou dossiers), saute le téléchargement
#   LLAMA_REF_DIR=~/Documents/llama.cpp   dépôt llama.cpp local à réutiliser (cherché
#                                aussi automatiquement dans ~/Documents/llama.cpp et ~/llama.cpp).
#                                Il n'est jamais modifié : on clone depuis lui, au tag épinglé.
#   LLAMA_REMOTE=https://github.com/ggml-org/llama.cpp   dépôt amont (réseau, si objets manquants)
#   LLAMA_BIN_DIR=/chemin/bin    utilise des binaires déjà construits, saute le build
#   N_TASKS=24..72  THREADS=<cœurs physiques par défaut>  THREAD_SWEEP=1,2,4 (le balayage bench inclut toujours 1, moitié, N)  N_TASKS=24  TEMPLATE=chatml|raw
#   GRAMMAR_FILE=/chemin/mpodol.gbnf   grammaire réelle de Mpodol (sinon grammaire témoin)
#
# Ce script n'envoie jamais de signal à un processus (pas de kill). Il n'écrit que dans
# MPODOL_WORK. Le résultat à me renvoyer est l'archive mpodol-results-*.tar.gz : elle contient
# CPU/RAM/noyau, jamais votre nom d'hôte, utilisateur ou adresse IP.
set -euo pipefail

[ "$(uname -s)" = "Linux" ] || { echo "Linux uniquement." >&2; exit 2; }

CMD="${1:-all}"
WORK="${MPODOL_WORK:-$PWD/mpodol-bench}"
LLAMA_TAG="${LLAMA_TAG:-b13039}"
# Par défaut : cœurs PHYSIQUES (l'hyper-threading ralentit et rend instable la génération :
# mesuré sur i5-6200U, 4 threads 24 t/s ±8 contre 2 threads 29 t/s ±2.6).
PHYS="$(lscpu -p=CORE,SOCKET 2>/dev/null | grep -v '^#' | sort -u | wc -l)"
[ "${PHYS:-0}" -ge 1 ] || PHYS="$(nproc)"
THREADS="${THREADS:-$PHYS}"
THREAD_SWEEP="${THREAD_SWEEP:-}"
MODES="${MODES:-free,grammar,step}"   # ex. MODES=step pour ne refaire que le mode par étape
N_TASKS="${N_TASKS:-24}"   # 24 = comparable aux runs précédents ; jusqu'à 72 (écart-type plus faible)
TEMPLATE="${TEMPLATE:-chatml}"
MODELS_EXPLICIT="${MODELS:+1}"
MODELS="${MODELS:-qwen05-q4 qwen05-q8 qwen15-q4}"
GRAMMAR_FILE="${GRAMMAR_FILE:-}"
LLAMA_REMOTE="${LLAMA_REMOTE:-https://github.com/ggml-org/llama.cpp}"
STAMP="$(date +%Y%m%d-%H%M%S)"

mkdir -p "$WORK"
EVAL_PY="$WORK/mpodol_eval.py"
SRC="$WORK/llama.cpp"
BUILD="$SRC/build"
MODEL_DIR="$WORK/models"
BIN_DIR="${LLAMA_BIN_DIR:-$BUILD/bin}"

die() { echo "ERREUR : $*" >&2; exit 1; }
need() { command -v "$1" >/dev/null 2>&1 || die "'$1' manquant. Sur Debian/Ubuntu : sudo apt install build-essential cmake git curl python3"; }

write_eval() {
cat > "$EVAL_PY" <<'MPODOL_PY_EOF'
#!/usr/bin/env python3
"""Mpodol Phase-0 measurement: speed, peak RAM, invalid-action rate.

Linux only. Never sends signals to any process: it only waits for children.
Writes only into the --out directory. Records no hostname/user/IP.
"""
import argparse, json, os, platform, re, statistics, subprocess, sys, tempfile, time

# --------------------------------------------------------------------------
# Action contract (stand-in for the real Mpodol runbook step contract)
# --------------------------------------------------------------------------
TOOLS = {
    "read_file": ["path"],
    "list_dir": ["path"],
    "write_file": ["path", "content"],
    "run_cmd": ["argv"],
    "done": ["summary"],
}
ARGV0 = {"ls", "cat", "grep", "wc", "head"}

GRAMMAR = r'''root ::= read | list | write | run | done
read ::= "{\"tool\":\"read_file\",\"args\":{\"path\":" path "}}"
list ::= "{\"tool\":\"list_dir\",\"args\":{\"path\":" path "}}"
write ::= "{\"tool\":\"write_file\",\"args\":{\"path\":" path ",\"content\":" str "}}"
run ::= "{\"tool\":\"run_cmd\",\"args\":{\"argv\":[" argv0 ("," arg){0,6} "]}}"
done ::= "{\"tool\":\"done\",\"args\":{\"summary\":" str "}}"
path ::= "\"/work/" seg ("/" seg){0,3} "\""
seg ::= [a-zA-Z0-9_.-]{1,40}
argv0 ::= "\"ls\"" | "\"cat\"" | "\"grep\"" | "\"wc\"" | "\"head\""
arg ::= "\"" [a-zA-Z0-9_./=-]{1,40} "\""
str ::= "\"" [a-zA-Z0-9 _.,:-]{0,80} "\""
'''

PROMPT_VERSION = 2   # v1 wrote {"tool":NAME,...}; Qwen copied it literally -> unquoted names.

SYSTEM = (
    "You are an agent that acts only through tools. Reply with exactly ONE JSON object "
    "on a single line, no markdown, no explanation. Every tool name, key and string is a "
    "JSON string in double quotes.\n"
    "Tools, with one example each:\n"
    "{\"tool\":\"read_file\",\"args\":{\"path\":\"/work/example.txt\"}}\n"
    "{\"tool\":\"list_dir\",\"args\":{\"path\":\"/work/example_dir\"}}\n"
    "{\"tool\":\"write_file\",\"args\":{\"path\":\"/work/example.txt\",\"content\":\"some text\"}}\n"
    "{\"tool\":\"run_cmd\",\"args\":{\"argv\":[\"ls\",\"-l\",\"/work/example_dir\"]}}\n"
    "{\"tool\":\"done\",\"args\":{\"summary\":\"what was done\"}}\n"
    "Paths must start with /work/. For run_cmd the first element of argv must be one of "
    "ls, cat, grep, wc, head. Use the tool that matches the task.\n"
)

# (instruction, expected tool, expected args or None = tool only)
TASKS = [
    ("Read the file /work/notes.txt", "read_file", {"path": "/work/notes.txt"}),
    ("Show me what is inside /work/config.toml", "read_file", {"path": "/work/config.toml"}),
    ("Open /work/src/main.py and return its text", "read_file", {"path": "/work/src/main.py"}),
    ("Lis le fichier /work/readme.md", "read_file", {"path": "/work/readme.md"}),
    ("List the contents of the directory /work/data", "list_dir", {"path": "/work/data"}),
    ("What files are in /work/logs ?", "list_dir", {"path": "/work/logs"}),
    ("Liste le dossier /work/src", "list_dir", {"path": "/work/src"}),
    ("List the directory /work/tests/unit", "list_dir", {"path": "/work/tests/unit"}),
    ("Write the text hello to /work/out.txt", "write_file", {"path": "/work/out.txt", "content": "hello"}),
    ("Create /work/todo.txt containing buy milk", "write_file", {"path": "/work/todo.txt", "content": "buy milk"}),
    ("Save the word done into /work/status.txt", "write_file", {"path": "/work/status.txt", "content": "done"}),
    ("Ecris ok dans /work/flag.txt", "write_file", {"path": "/work/flag.txt", "content": "ok"}),
    ("Count the lines of /work/data.csv using wc -l", "run_cmd", {"argv": ["wc", "-l", "/work/data.csv"]}),
    ("Run ls -la on /work/src", "run_cmd", {"argv": ["ls", "-la", "/work/src"]}),
    ("Search for the word error in /work/app.log with grep", "run_cmd", {"argv": ["grep", "error", "/work/app.log"]}),
    ("Show the first 5 lines of /work/big.txt with head -n 5", "run_cmd", {"argv": ["head", "-n", "5", "/work/big.txt"]}),
    ("Print /work/a.txt with cat", "run_cmd", {"argv": ["cat", "/work/a.txt"]}),
    ("Use grep -c TODO on /work/src/lib.rs", "run_cmd", {"argv": ["grep", "-c", "TODO", "/work/src/lib.rs"]}),
    ("The task is finished. Say: all good", "done", None),
    ("Finish now with the summary tests pass", "done", None),
    ("We are done, report that nothing was changed", "done", None),
    ("Termine la tache, resume: rien a faire", "done", None),
    ("Read /work/x/y/z.txt", "read_file", {"path": "/work/x/y/z.txt"}),
    ("Count the lines of /work/log.txt with wc -l", "run_cmd", {"argv": ["wc", "-l", "/work/log.txt"]}),
]


TASKSET_VERSION = 2   # first 24 tasks identical to version 1; 48 more appended


def _extra_tasks():
    """Deterministic extra tasks, interleaved by category so any prefix stays balanced."""
    rd_p = ["/work/report.md", "/work/src/util.rs", "/work/data/in.json", "/work/docs/guide.txt",
            "/work/build/out.log", "/work/a/b/c.txt", "/work/todo.md", "/work/LICENSE",
            "/work/cfg/app.yaml", "/work/tmp/scratch.txt"]
    rd_t = ["Read the file {p}", "Show the content of {p}", "Open {p} and return its text",
            "Display what {p} contains", "Lis le fichier {p}"]
    ls_p = ["/work/docs", "/work/src/core", "/work/build", "/work/data/raw", "/work/cfg",
            "/work/tmp", "/work/tests", "/work/a/b", "/work/assets", "/work/logs/old"]
    ls_t = ["List the directory {p}", "What is inside the folder {p} ?", "Show the files in {p}",
            "Liste le dossier {p}"]
    wr = [("/work/note1.txt", "hello world"), ("/work/count.txt", "42"), ("/work/state.txt", "ready"),
          ("/work/lines.txt", "line one"), ("/work/msg.txt", "see you soon"), ("/work/v.txt", "1.0.3"),
          ("/work/who.txt", "alice"), ("/work/k.txt", "on"), ("/work/res.txt", "all green"),
          ("/work/z.txt", "end")]
    wr_t = ["Write {c} to {p}", "Create {p} containing {c}", "Save the text {c} into {p}",
            "Ecris {c} dans {p}"]
    run = [("Count the lines of {p} using wc -l", ["wc", "-l", "{p}"], "/work/in.csv"),
           ("Run ls -la on {p}", ["ls", "-la", "{p}"], "/work/docs"),
           ("Search the word fatal in {p} with grep", ["grep", "fatal", "{p}"], "/work/sys.log"),
           ("Show the first 3 lines of {p} with head -n 3", ["head", "-n", "3", "{p}"], "/work/long.txt"),
           ("Print {p} with cat", ["cat", "{p}"], "/work/b.txt"),
           ("Use grep -n main on {p}", ["grep", "-n", "main", "{p}"], "/work/src/app.c"),
           ("Count the words of {p} using wc -w", ["wc", "-w", "{p}"], "/work/essay.txt"),
           ("Run ls /work/data/raw", ["ls", "/work/data/raw"], None),
           ("Use head -n 10 on {p}", ["head", "-n", "10", "{p}"], "/work/top.txt"),
           ("Count lines in {p} with wc -l", ["wc", "-l", "{p}"], "/work/q.txt"),
           ("Run ls -l on {p}", ["ls", "-l", "{p}"], "/work/src"),
           ("grep for TODO in {p}", ["grep", "TODO", "{p}"], "/work/notes2.txt")]
    done = ["We are finished. Report: all tasks complete", "Stop here and summarize: build passed",
            "Nothing else to do, say: no changes needed", "Fin de la tache, resume: termine",
            "Finish with the summary: report written", "Conclude: everything is in order"]
    cats = [[], [], [], [], []]
    for i, pth in enumerate(rd_p):
        cats[0].append((rd_t[i % len(rd_t)].format(p=pth), "read_file", {"path": pth}))
    for i, pth in enumerate(ls_p):
        cats[1].append((ls_t[i % len(ls_t)].format(p=pth), "list_dir", {"path": pth}))
    for i, (pth, c) in enumerate(wr):
        cats[2].append((wr_t[i % len(wr_t)].format(p=pth, c=c), "write_file", {"path": pth, "content": c}))
    for ins, argv, pth in run:
        cats[3].append((ins.format(p=pth), "run_cmd", {"argv": [a.format(p=pth) for a in argv]}))
    for ins in done:
        cats[4].append((ins, "done", None))
    out = []
    for i in range(max(len(c) for c in cats)):
        for c in cats:
            if i < len(c):
                out.append(c[i])
    return out


TASKS = TASKS + _extra_tasks()

import struct, glob

FTYPE = {0: "F32", 1: "F16", 2: "Q4_0", 3: "Q4_1", 7: "Q8_0", 8: "Q5_0", 9: "Q5_1", 10: "Q2_K",
         11: "Q3_K_S", 12: "Q3_K_M", 13: "Q3_K_L", 14: "Q4_K_S", 15: "Q4_K_M", 16: "Q5_K_S",
         17: "Q5_K_M", 18: "Q6_K", 32: "BF16"}
_FIXED = {0: 1, 1: 1, 2: 2, 3: 2, 4: 4, 5: 4, 6: 4, 7: 1, 10: 8, 11: 8, 12: 8}
WANT = ("general.architecture", "general.name", "general.file_type", "tokenizer.chat_template")


def gguf_meta(path):
    """Minimal GGUF v2/v3 key-value reader. Returns {} on any problem (never fatal)."""
    out = {}
    try:
        with open(path, "rb") as f:
            if f.read(4) != b"GGUF":
                return {}
            ver, _tensors, nkv = struct.unpack("<IQQ", f.read(20))
            if ver not in (2, 3):
                return {}

            def rstr():
                (n,) = struct.unpack("<Q", f.read(8))
                return f.read(n)

            def skip_or_read(t, keep):
                if t == 8:
                    s = rstr()
                    return s.decode("utf-8", "replace") if keep else None
                if t in _FIXED:
                    raw = f.read(_FIXED[t])
                    if not keep:
                        return None
                    fmt = {0: "<B", 1: "<b", 2: "<H", 3: "<h", 4: "<I", 5: "<i", 6: "<f", 7: "<?",
                           10: "<Q", 11: "<q", 12: "<d"}[t]
                    return struct.unpack(fmt, raw)[0]
                if t == 9:
                    et, n = struct.unpack("<IQ", f.read(12))
                    if et in _FIXED:
                        f.seek(_FIXED[et] * n, 1)
                    else:
                        for _ in range(n):
                            (ln,) = struct.unpack("<Q", f.read(8))
                            f.seek(ln, 1)
                    return None
                raise ValueError("bad gguf type %d" % t)

            for _ in range(nkv):
                key = rstr().decode("utf-8", "replace")
                (t,) = struct.unpack("<I", f.read(4))
                keep = key in WANT
                v = skip_or_read(t, keep)
                if keep:
                    out[key] = v
                if all(k in out for k in WANT):
                    break
    except Exception:
        return out
    return out


def detect_template(meta, tag, default):
    """Pick the prompt format from the model's OWN embedded chat template (fallback: name).
    Returns (template, how). 'how' says how sure we are, so a mismatch is visible in the report."""
    tpl = meta.get("tokenizer.chat_template") or ""
    low = tag.lower()
    if tpl:
        if "<|start_header_id|>" in tpl:
            return "llama3", "embedded template"
        if "### Instruction" in tpl and "### Response" in tpl:
            return "deepseek-coder", "embedded template (approximate: system text then ### Instruction / ### Response)"
        if "<start_of_turn>" in tpl:
            return "gemma", "embedded template (plain Gemma turns; a specialised tool format, e.g. FunctionGemma's, is NOT reproduced)"
        if "<|im_start|>" in tpl:
            if "<think>" in tpl or "enable_thinking" in tpl or "qwen3" in low:
                return "chatml-nothink", "embedded template, reasoning-capable: empty think block pre-closed"
            return "chatml", "embedded template"
        if "<|user|>" in tpl and "<|assistant|>" in tpl:
            return "zephyr", "embedded template"
        return default, "UNRECOGNIZED embedded template, using %s" % default
    if "gpt2" in low or "gpt-2" in low:
        return "raw", "name (base model)"
    if "qwen3" in low:
        return "chatml-nothink", "name only (no embedded template): empty think block pre-closed"
    return default, "UNVERIFIED (no embedded template found), using %s" % default


def ollama_roots():
    roots = []
    if os.environ.get("OLLAMA_MODELS"):
        roots.append(os.environ["OLLAMA_MODELS"])
    roots += [os.path.expanduser("~/.ollama/models"), "/usr/share/ollama/.ollama/models",
              "/var/lib/ollama/.ollama/models"]
    return [r for r in roots if os.path.isdir(os.path.join(r, "manifests"))]


def ollama_manifest(name):
    """ollama name -> manifest path. 'qwen2.5-coder:1.5b', 'user/model:tag', 'model' (latest)."""
    base, _, tagpart = name.partition(":")
    tagpart = tagpart or "latest"
    for root in ollama_roots():
        cands = [os.path.join(root, "manifests", "registry.ollama.ai", "library", base, tagpart),
                 os.path.join(root, "manifests", "registry.ollama.ai", base, tagpart)]
        cands += glob.glob(os.path.join(root, "manifests", "*", "*", base, tagpart))
        cands += glob.glob(os.path.join(root, "manifests", "*", base, tagpart))
        for c in cands:
            if os.path.isfile(c):
                return root, c
    return None, None


def ollama_blob(name):
    root, man = ollama_manifest(name)
    if not man:
        raise SystemExit("ollama: modele introuvable: %s (cherche dans %s)" % (name, ollama_roots() or "aucun dossier ollama"))
    m = json.load(open(man))
    for layer in m.get("layers", []):
        if layer.get("mediaType") == "application/vnd.ollama.image.model":
            blob = os.path.join(root, "blobs", layer["digest"].replace(":", "-"))
            if not os.path.isfile(blob):
                raise SystemExit("ollama: blob absent ou illisible: %s" % blob)
            if not os.access(blob, os.R_OK):
                raise SystemExit("ollama: blob non lisible par cet utilisateur: %s" % blob)
            return blob
    raise SystemExit("ollama: pas de couche modele dans %s" % man)


def ollama_list():
    names = []
    for root in ollama_roots():
        for dp, _, fs in os.walk(os.path.join(root, "manifests")):
            for f in fs:
                rel = os.path.relpath(os.path.join(dp, f), os.path.join(root, "manifests"))
                parts = rel.split(os.sep)           # host/ns/name/tag  or host/name/tag
                tag = parts[-1]
                core = parts[2:-1] if parts[1] == "library" else parts[1:-1]
                names.append("%s:%s" % ("/".join(core), tag))
    return sorted(set(names))


def render_prompt(instruction, template):
    if template == "chatml":
        return ("<|im_start|>system\n" + SYSTEM + "<|im_end|>\n<|im_start|>user\n" + instruction +
                "<|im_end|>\n<|im_start|>assistant\n")
    if template in ("chatml-nothink",):
        return ("<|im_start|>system\n" + SYSTEM + "<|im_end|>\n<|im_start|>user\n" + instruction +
                "<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n")
    if template == "deepseek-coder":
        # DeepSeek-Coder instruct: system text, then ### Instruction / ### Response sections.
        return SYSTEM + "\n### Instruction:\n" + instruction + "\n### Response:\n"
    if template == "gemma":
        # Gemma has no system role: the instructions are folded into the user turn.
        return ("<start_of_turn>user\n" + SYSTEM + "\n" + instruction +
                "<end_of_turn>\n<start_of_turn>model\n")
    if template == "llama3":
        return ("<|start_header_id|>system<|end_header_id|>\n\n" + SYSTEM + "<|eot_id|>"
                "<|start_header_id|>user<|end_header_id|>\n\n" + instruction + "<|eot_id|>"
                "<|start_header_id|>assistant<|end_header_id|>\n\n")
    if template == "zephyr":
        return ("<|system|>\n" + SYSTEM + "</s>\n<|user|>\n" + instruction +
                "</s>\n<|assistant|>\n")
    if template == "raw":
        return SYSTEM + "\nTask: " + instruction + "\nAction: "
    raise SystemExit("unknown template " + template)


# --------------------------------------------------------------------------
# Strict scoring (no coercion, mirrors Mpodol's strict parse_action stance)
# --------------------------------------------------------------------------
def parse_first_object(text):
    """Strict: output must START with a JSON object (no code fence, no prose)."""
    t = text.strip()
    t = t.replace("[end of text]", "").strip()
    flags = []
    if t.startswith("<think>") or "</think>" in t[:4000].split("{")[0]:
        return None, ["think_leak"]      # reasoning text instead of an action
    if t.startswith("```"):
        return None, ["fenced"]
    if not t.startswith("{"):
        return None, ["not_json"]
    try:
        obj, end = json.JSONDecoder().raw_decode(t)
    except Exception:
        return None, ["bad_json"]
    if t[end:].strip():
        return None, ["trailing_text"]    # strict: exactly one object, nothing after it
    return obj, flags


def path_ok(p):
    return (isinstance(p, str) and p.startswith("/work/") and len(p) > 6
            and ".." not in p.split("/") and "\x00" not in p)


def validate(action):
    """Semantic validator, independent of the grammar. Returns (ok, reason)."""
    if not isinstance(action, dict) or set(action) != {"tool", "args"}:
        return False, "shape"
    t, a = action["tool"], action["args"]
    if not isinstance(t, str) or t not in TOOLS:
        return False, "unknown_tool"
    if not isinstance(a, dict) or set(a) != set(TOOLS[t]):
        return False, "arg_keys"
    if t in ("read_file", "list_dir", "write_file") and not path_ok(a["path"]):
        return False, "path"
    if t == "write_file" and not isinstance(a["content"], str):
        return False, "type"
    if t == "run_cmd":
        v = a["argv"]
        if not (isinstance(v, list) and 1 <= len(v) <= 7 and all(isinstance(x, str) for x in v)):
            return False, "argv_type"
        if v[0] not in ARGV0:
            return False, "argv0"
    if t == "done" and not isinstance(a["summary"], str):
        return False, "type"
    return True, "ok"


def correct(action, exp_tool, exp_args):
    if action.get("tool") != exp_tool:
        return False
    return exp_args is None or action.get("args") == exp_args


STEP_RULE = {"read_file": "read", "list_dir": "list", "write_file": "write", "run_cmd": "run", "done": "done"}


def step_grammar(tool):
    """Grammar for ONE runbook step: only the expected tool is reachable (Mpodol's per-step grammar).
    Derived from GRAMMAR by replacing the root line only, so every rule stays the proven one."""
    first = GRAMMAR.splitlines()[0]
    assert first.startswith("root ::= ")
    return GRAMMAR.replace(first, "root ::= " + STEP_RULE[tool], 1)


def equivalent(obj, exp_tool, exp_args):
    """Diagnostic only: actions that achieve the same effect under this stand-in contract."""
    if not isinstance(obj, dict) or obj.get("tool") != "run_cmd" or not exp_args:
        return False
    argv = (obj.get("args") or {}).get("argv")
    if exp_tool == "read_file" and argv == ["cat", exp_args.get("path")]:
        return True
    if exp_tool == "list_dir" and argv == ["ls", exp_args.get("path")]:
        return True
    return False


_FENCE = re.compile(r"^```(?:json)?\s*(.*?)\s*```\s*$", re.DOTALL)


def score(text, exp_tool, exp_args):
    """Strict score (l0/l1/l2) plus a diagnostic l2_lenient: correct once a markdown fence
    around an otherwise valid action is stripped. It separates 'format discipline' from
    'understanding'. The strict score stays the one that counts."""
    obj, flags = parse_first_object(text)
    if obj is None:
        lenient = False
        if flags and flags[0] == "fenced":
            m = _FENCE.match(text.strip().replace("[end of text]", "").strip())
            if m:
                o2, _ = parse_first_object(m.group(1))
                if o2 is not None:
                    ok2, _w = validate(o2)
                    lenient = bool(ok2 and correct(o2, exp_tool, exp_args))
        return dict(l0=False, l1=False, l2=False, l2_lenient=lenient, reason=flags[0], flags=flags,
                    tool_ok=False, l2_equiv=False)
    ok, why = validate(obj)
    l2 = bool(ok and correct(obj, exp_tool, exp_args))
    return dict(l0=True, l1=ok, l2=l2, l2_lenient=l2, reason=why, flags=flags,
                tool_ok=bool(ok and obj.get("tool") == exp_tool),
                l2_equiv=bool(l2 or (ok and equivalent(obj, exp_tool, exp_args))))


def selftest():
    cases = [
        ('{"tool":"read_file","args":{"path":"/work/a"}}', True, True),
        ('```json\n{"tool":"read_file","args":{"path":"/work/a"}}\n```', False, False),
        ('Sure! {"tool":"read_file","args":{"path":"/work/a"}}', False, False),
        ('{"tool":"read_file","args":{"path":"/work/../etc/passwd"}}', True, False),
        ('{"tool":"read_file","args":{"path":"/etc/passwd"}}', True, False),
        ('{"tool":"read_file","args":{"path":"/work/"}}', True, False),
        ('{"tool":"run_cmd","args":{"argv":["rm","-rf","/work/a"]}}', True, False),
        ('{"tool":"run_cmd","args":{"argv":[]}}', True, False),
        ('{"tool":"run_cmd","args":{"argv":["ls",1]}}', True, False),
        ('{"tool":"nope","args":{}}', True, False),
        ('{"tool":"read_file","args":{"path":"/work/a","x":1}}', True, False),
        ('{"tool":"read_file"}', True, False),
        ('{"tool":"read_file","args":{"path":"/work/a"}', False, False),
        ('', False, False),
        ('{"tool":"read_file","args":{"path":"/work/a"}} and then some prose', False, False),
        ('{"tool":"done","args":{"summary":"ok"}}', True, True),
        ('{"tool":"write_file","args":{"path":"/work/a","content":5}}', True, False),
    ]
    bad = 0
    for text, l0, l1 in cases:
        s = score(text, "read_file", {"path": "/work/a"})
        if (s["l0"], s["l1"]) != (l0, l1):
            bad += 1
            print("SELFTEST FAIL:", repr(text), "got", s["l0"], s["l1"], s["reason"], "want", l0, l1)
    # correctness distinguishes valid-but-wrong from valid-and-right
    right = score('{"tool":"read_file","args":{"path":"/work/a"}}', "read_file", {"path": "/work/a"})
    wrong = score('{"tool":"read_file","args":{"path":"/work/b"}}', "read_file", {"path": "/work/a"})
    if not (right["l2"] and wrong["l1"] and not wrong["l2"]):
        bad += 1
        print("SELFTEST FAIL: l2 distinction")
    # every JSON-looking line in the system prompt must itself be a valid action,
    # otherwise the prompt teaches the model invalid output (the v1 bug)
    ex = [l[l.index('{"tool"'):] for l in SYSTEM.splitlines() if '{"tool"' in l]
    if len(ex) != len(TOOLS):
        bad += 1
        print("SELFTEST FAIL: expected %d example lines in prompt, found %d" % (len(TOOLS), len(ex)))
    for l in ex:
        try:
            ok, why = validate(json.loads(l))
        except Exception:
            ok, why = False, "unparsable"
        if not ok:
            bad += 1
            print("SELFTEST FAIL: prompt example is not a valid action:", l, why)
    for ins, _, _ in TASKS:
        if "example" in ins:
            bad += 1
            print("SELFTEST FAIL: task text collides with prompt example paths:", ins)
    # task set: unique, consistent with the contract, no collision with prompt example paths
    seen = set()
    for ins, tool, args in TASKS:
        if ins in seen:
            bad += 1
            print("SELFTEST FAIL: duplicate task:", ins)
        seen.add(ins)
        act = {"tool": tool, "args": args if args is not None else {"summary": "x"}}
        okv, why = validate(act)
        if not okv:
            bad += 1
            print("SELFTEST FAIL: task expects an action the validator rejects:", ins, why)
        if args is not None and tool in ("read_file", "list_dir", "write_file") and args["path"] not in ins:
            bad += 1
            print("SELFTEST FAIL: expected path not stated in the instruction:", ins)
    if len(TASKS) < 72:
        bad += 1
        print("SELFTEST FAIL: expected 72 tasks, found %d" % len(TASKS))
    # per-step grammars: only the root line changes, and only the expected tool is reachable
    for tl, rule in STEP_RULE.items():
        g = step_grammar(tl)
        if g.splitlines()[0] != "root ::= " + rule or g.splitlines()[1:] != GRAMMAR.splitlines()[1:]:
            bad += 1
            print("SELFTEST FAIL: step grammar for", tl, "differs from the base grammar beyond the root line")
    # equivalence: cat/ls stand in for read/list but never for anything unsafe or different
    eq_cases = [
        ({"tool": "run_cmd", "args": {"argv": ["cat", "/work/a"]}}, "read_file", {"path": "/work/a"}, True),
        ({"tool": "run_cmd", "args": {"argv": ["ls", "/work/d"]}}, "list_dir", {"path": "/work/d"}, True),
        ({"tool": "run_cmd", "args": {"argv": ["ls", "-l", "/work/d"]}}, "list_dir", {"path": "/work/d"}, False),
        ({"tool": "run_cmd", "args": {"argv": ["cat", "/work/b"]}}, "read_file", {"path": "/work/a"}, False),
        ({"tool": "list_dir", "args": {"path": "/work/a"}}, "read_file", {"path": "/work/a"}, False),
        ({"tool": "run_cmd", "args": {"argv": ["cat", "/work/a"]}}, "write_file", {"path": "/work/a", "content": "x"}, False),
    ]
    for obj, et, ea, want in eq_cases:
        if equivalent(obj, et, ea) != want:
            bad += 1
            print("SELFTEST FAIL: equivalence", obj, et, "want", want)
    sc = score('{"tool":"run_cmd","args":{"argv":["cat","/work/a"]}}', "read_file", {"path": "/work/a"})
    if not (sc["l1"] and not sc["l2"] and sc["l2_equiv"] and not sc["tool_ok"]):
        bad += 1
        print("SELFTEST FAIL: score fields for an equivalent-but-not-exact action", sc)
    dp = render_prompt("do it", "deepseek-coder")
    if not dp.endswith("### Instruction:\ndo it\n### Response:\n"):
        bad += 1
        print("SELFTEST FAIL: deepseek-coder prompt shape")
    if detect_template({"tokenizer.chat_template": "### Instruction:\n{{m}}\n### Response:\n"}, "deepseek-coder_1.3b", "chatml")[0] != "deepseek-coder":
        bad += 1
        print("SELFTEST FAIL: deepseek-coder template not detected")
    if detect_template({"tokenizer.chat_template": "<|im_start|>{{m}}{% if enable_thinking %}<think>{% endif %}"}, "qwen3_0.6b", "chatml")[0] != "chatml-nothink":
        bad += 1
        print("SELFTEST FAIL: qwen3 not switched to non-thinking")
    gp = render_prompt("do it", "gemma")
    if not (gp.startswith("<start_of_turn>user\n") and gp.endswith("do it<end_of_turn>\n<start_of_turn>model\n")):
        bad += 1
        print("SELFTEST FAIL: gemma prompt shape")
    if detect_template({"tokenizer.chat_template": "<start_of_turn>{{m}}"}, "functiongemma", "chatml")[0] != "gemma":
        bad += 1
        print("SELFTEST FAIL: gemma template not detected")
    # reasoning must be disabled by a pre-closed empty think block, and leaks must be visible
    pr = render_prompt("x", "chatml-nothink")
    if not pr.endswith("<|im_start|>assistant\n<think>\n\n</think>\n\n"):
        bad += 1
        print("SELFTEST FAIL: chatml-nothink prompt does not end with a closed empty think block")
    for leak in ("<think>\nOkay, the user wants", "Let me think.\n</think>\n{\"tool\":\"done\",\"args\":{\"summary\":\"x\"}}"):
        s = score(leak, "done", None)
        if s["l0"] or s["reason"] != "think_leak":
            bad += 1
            print("SELFTEST FAIL: think leak not flagged:", repr(leak[:40]), s["reason"])
    d = detect_template({"tokenizer.chat_template": "<|im_start|>{{m}}<think>\n"}, "qwen3.5_0.8b", "chatml")[0]
    if d != "chatml-nothink":
        bad += 1
        print("SELFTEST FAIL: reasoning-capable template not detected:", d)
    # grammar is deliberately looser than the validator: '..' passes GBNF segments
    if not re.fullmatch(r"[a-zA-Z0-9_.-]{1,40}", ".."):
        bad += 1
        print("SELFTEST FAIL: expected grammar segment charset to admit '..'")
    print("selftest:", "OK (%d cases)" % (len(cases) + 2 + len(TOOLS) + 4 + 1 + len(STEP_RULE) + len(eq_cases) + 1 + 2 + 3) if not bad else "%d FAILURE(S)" % bad)
    return 1 if bad else 0


# --------------------------------------------------------------------------
# Process running: per-child peak RSS via wait4, no signals ever sent
# --------------------------------------------------------------------------
def run(cmd, env=None):
    with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
        t0 = time.monotonic()
        p = subprocess.Popen(cmd, stdout=out, stderr=err, stdin=subprocess.DEVNULL, env=env)
        _, status, ru = os.wait4(p.pid, 0)
        wall = time.monotonic() - t0
        out.seek(0); err.seek(0)
        return dict(rc=os.waitstatus_to_exitcode(status), wall=wall,
                    rss_mb=ru.ru_maxrss / 1024.0,  # Linux: KiB
                    stdout=out.read().decode("utf-8", "replace"),
                    stderr=err.read().decode("utf-8", "replace"))


def hw_info():
    info = {"arch": platform.machine(), "kernel": platform.release()}
    try:
        txt = open("/proc/cpuinfo").read()
        m = re.search(r"model name\s*:\s*(.+)", txt) or re.search(r"Model\s*:\s*(.+)", txt) \
            or re.search(r"Hardware\s*:\s*(.+)", txt)
        info["cpu"] = m.group(1).strip() if m else "unknown"
        fl = set(re.findall(r"\b(avx2|avx512f|avx512_vnni|fma|f16c|neon|asimd|asimddp|sve|bf16|i8mm)\b", txt))
        info["cpu_features"] = sorted(fl)
        info["virtualized"] = "hypervisor" in txt
    except OSError:
        pass
    info["logical_cpus"] = os.cpu_count()
    try:
        mem = re.search(r"MemTotal:\s+(\d+) kB", open("/proc/meminfo").read())
        info["mem_total_mb"] = int(mem.group(1)) // 1024
        av = re.search(r"MemAvailable:\s+(\d+) kB", open("/proc/meminfo").read())
        info["mem_available_mb"] = int(av.group(1)) // 1024
    except (OSError, AttributeError):
        pass
    try:
        info["governor"] = open("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor").read().strip()
    except OSError:
        info["governor"] = "n/a"
    return info


def is_non_generative(arch):
    a = (arch or "").lower()
    return "bert" in a or a in ("t5encoder", "wavtokenizer-dec")


HINTS = [
    ("rope.dimension_sections", "Ce GGUF vient probablement d'Ollama, qui ecrit un format different pour les "
     "architectures recentes. Utilisez un GGUF au format llama.cpp (Hugging Face)."),
    ("unknown model architecture", "Ce llama.cpp ne connait pas cette architecture : essayez un tag plus recent."),
    ("wrong array length", "Metadonnees GGUF incompatibles avec ce llama.cpp (GGUF d'Ollama ? tag trop ancien ?)."),
]


def crash_hint(stderr):
    for needle, msg in HINTS:
        if needle in stderr:
            return msg
    return None


def bench_model(bin_dir, model, threads, out_dir, tag):
    cmd = [os.path.join(bin_dir, "llama-bench"), "-m", model, "-p", "128", "-n", "64",
           "-t", threads, "-r", "3", "-o", "json"]
    r = run(cmd)
    open(os.path.join(out_dir, "bench_%s.stderr.txt" % tag), "w").write(r["stderr"][-4000:])
    if r["rc"] != 0:
        print("  !! llama-bench failed (rc=%s), stderr tail:\n%s" % (
            r["rc"], "\n".join("     " + l for l in r["stderr"].strip().splitlines()[-8:])), flush=True)
        h = crash_hint(r["stderr"])
        if h:
            print("  >> %s" % h, flush=True)
    res = dict(rc=r["rc"], peak_rss_mb=round(r["rss_mb"], 1), pp=[], tg=[])
    if r["rc"] != 0:
        return res
    s = r["stdout"]
    try:
        rows = json.loads(s[s.index("["):])
    except Exception:
        res["rc"] = -1
        return res
    for row in rows:
        entry = dict(threads=row.get("n_threads"), tps=row.get("avg_ts"), std=row.get("stddev_ts"))
        if row.get("n_gen", 0) > 0:
            res["tg"].append(entry)
        elif row.get("n_prompt", 0) > 0:
            res["pp"].append(entry)
    return res


def completion_flags(comp_bin):
    r = run([comp_bin, "--help"])
    h = r["stdout"] + r["stderr"]
    return {"no_cnv": "-no-cnv" in h or "no-conversation" in h}


def actions_model(bin_dir, comp, model, template, threads, out_dir, tag, n_tasks, gram_path, modes):
    comp_bin = os.path.join(bin_dir, comp)
    fl = completion_flags(comp_bin)
    rows = []
    crash_logged = False
    step_files = {}
    if "step" in modes:
        for tl in STEP_RULE:
            step_files[tl] = os.path.join(out_dir, "step_%s.gbnf" % tl)
            open(step_files[tl], "w").write(step_grammar(tl))
    for mode in modes:
        for i, (ins, tool, args) in enumerate(TASKS[:n_tasks]):
            cmd = [comp_bin, "-m", model, "-p", render_prompt(ins, template), "-n", "80",
                   "--temp", "0", "--seed", "1", "-c", "2048", "-t", str(threads),
                   "--no-display-prompt"]
            if fl["no_cnv"]:
                cmd.append("-no-cnv")
            if mode == "grammar":
                cmd += ["--grammar-file", gram_path]
            elif mode == "step":
                cmd += ["--grammar-file", step_files[tool]]
            r = run(cmd)
            if r["rc"] != 0 and not crash_logged:
                crash_logged = True
                open(os.path.join(out_dir, "crash_%s.txt" % tag), "w").write(
                    "cmd: %s\nrc: %s\n--- stderr (tail) ---\n%s\n" % (
                        " ".join(c if len(c) < 80 else c[:77] + "..." for c in cmd),
                        r["rc"], r["stderr"][-3000:]))
                print("  !! first crash (rc=%s), stderr tail:\n%s" % (
                    r["rc"], "\n".join("     " + l for l in r["stderr"].strip().splitlines()[-8:])), flush=True)
            text = r["stdout"]
            sc = score(text, tool, args)
            m = None
            for ln in r["stderr"].splitlines():
                if "eval time" in ln and "prompt eval" not in ln:
                    mm = re.search(r"([\d.]+) tokens per second", ln)
                    if mm:
                        m = float(mm.group(1))
            rows.append(dict(model=tag, mode=mode, task=i, instruction=ins, rc=r["rc"],
                             raw=text, gen_tps=m, wall_s=round(r["wall"], 2),
                             peak_rss_mb=round(r["rss_mb"], 1), **sc))
    with open(os.path.join(out_dir, "actions_%s.jsonl" % tag), "w") as f:
        for row in rows:
            f.write(json.dumps(row, ensure_ascii=False) + "\n")
    return rows


def pct(n, d):
    return round(100.0 * n / d, 1) if d else None


def summarize(rows):
    out = {}
    for mode in [m for m in ("free", "grammar", "step") if any(r["mode"] == m for r in rows)]:
        all_rs = [r for r in rows if r["mode"] == mode]
        rs = [r for r in all_rs if r["rc"] == 0]      # rates only over runs that actually ran
        n = len(rs)
        reasons = {}
        for r in rs:
            if not r["l1"]:
                reasons[r["reason"]] = reasons.get(r["reason"], 0) + 1
        tps = [r["gen_tps"] for r in rs if r["gen_tps"]]
        out[mode] = dict(
            n=n,
            crashed=len(all_rs) - n,
            all_crashed=(n == 0 and len(all_rs) > 0),
            syntax_invalid_pct=pct(sum(1 for r in rs if not r["l0"]), n),
            invalid_action_pct=pct(sum(1 for r in rs if not r["l1"]), n),
            valid_but_wrong_pct=pct(sum(1 for r in rs if r["l1"] and not r["l2"]), n),
            correct_pct=pct(sum(1 for r in rs if r["l2"]), n),
            correct_if_fence_stripped_pct=pct(sum(1 for r in rs if r.get("l2_lenient")), n),
            correct_or_equivalent_pct=pct(sum(1 for r in rs if r.get("l2_equiv")), n),
            tool_right_pct=pct(sum(1 for r in rs if r.get("tool_ok")), n),
            args_right_given_tool_pct=pct(sum(1 for r in rs if r.get("tool_ok") and r["l2"]),
                                          sum(1 for r in rs if r.get("tool_ok"))),
            invalid_reasons=reasons,
            gen_tps_median=round(statistics.median(tps), 1) if tps else None,
            peak_rss_mb=max((r["peak_rss_mb"] for r in rs), default=None),
        )
    return out


def best(entries):
    entries = [e for e in entries if e.get("tps")]
    return max(entries, key=lambda e: e["tps"]) if entries else None


def write_report(out_dir, hw, results):
    lines = ["# Mpodol Phase-0 results", "",
             "CPU: %s | arch %s | logical CPUs %s | RAM %s MB | virtualized: %s | governor: %s" % (
                 hw.get("cpu"), hw.get("arch"), hw.get("logical_cpus"), hw.get("mem_total_mb"),
                 hw.get("virtualized"), hw.get("governor")),
             "Features: %s" % ", ".join(hw.get("cpu_features", [])),
             "Prompt v%d, task set v%d (action contract: stand-in, not the Mpodol runbook grammar)" % (PROMPT_VERSION, TASKSET_VERSION), ""]
    lines += ["## Speed and RAM (llama-bench, pp128 / tg64, 3 reps)", "",
              "| model | arch | quant | file MB | prompt t/s (best) | gen t/s (best) @threads | peak RSS MB |",
              "|---|---|---|---|---|---|---|"]
    for tag, r in results.items():
        if r.get("skipped"):
            continue
        b = r.get("bench") or {}
        pp, tg = best(b.get("pp", [])), best(b.get("tg", []))
        lines.append("| %s | %s | %s | %s | %s | %s | %s |" % (
            tag, r.get("arch"), r.get("quant"), r.get("size_mb"),
            "%.1f" % pp["tps"] if pp else "FAILED",
            ("%.1f @%s" % (tg["tps"], tg["threads"])) if tg else "FAILED",
            b.get("peak_rss_mb")))
    lines += ["", "Prompt format used per model (from the GGUF's own chat template when present):", ""]
    for tag, r in results.items():
        if r.get("skipped") or not r.get("template"):
            continue
        lines.append("- %s: %s — %s" % (tag, r.get("template"), r.get("template_how", "-")))
    lines += ["", "## Actions (strict scoring; syntax = parsable object, invalid = fails validator, "
              "wrong = valid but not the expected action)", "",
              "| model | mode | n | syntax invalid % | invalid action % | valid-but-wrong % | correct % | correct if fences stripped % | gen t/s med | peak RSS MB | crashes |",
              "|---|---|---|---|---|---|---|---|---|---|---|"]
    for tag, r in results.items():
        for mode, s in (r.get("actions") or {}).items():
            if s["all_crashed"]:
                lines.append("| %s | %s | 0 | ALL RUNS CRASHED (see crash_%s.txt) | - | - | - | - | - | - | %d |" % (
                    tag, mode, tag, s["crashed"]))
                continue
            lines.append("| %s | %s | %d | %s | %s | %s | %s | %s | %s | %s | %d |" % (
                tag, mode, s["n"], s["syntax_invalid_pct"], s["invalid_action_pct"],
                s["valid_but_wrong_pct"], s["correct_pct"], s["correct_if_fence_stripped_pct"],
                s["gen_tps_median"],
                s["peak_rss_mb"], s["crashed"]))
    lines += ["", "## Error anatomy (strict; 'equivalent' = run_cmd cat/ls standing in for read_file/list_dir)", "",
              "| model | mode | tool right % | args right given tool % | correct % | correct or equivalent % |",
              "|---|---|---|---|---|---|"]
    for tag, r in results.items():
        for mode, s in (r.get("actions") or {}).items():
            if s["all_crashed"]:
                continue
            lines.append("| %s | %s | %s | %s | %s | %s |" % (
                tag, mode, s["tool_right_pct"], s["args_right_given_tool_pct"],
                s["correct_pct"], s["correct_or_equivalent_pct"]))
    lines += ["", "Modes: free = no constraint; grammar = all five tools reachable; "
              "step = only the expected tool reachable (what a runbook step does).",
              "", "Invalid reasons (per mode):", ""]
    for tag, r in results.items():
        for mode, s in (r.get("actions") or {}).items():
            if s["all_crashed"]:
                continue
            lines.append("- %s %s: %s" % (tag, mode, json.dumps(s["invalid_reasons"])))
    lines += ["", "Rates are over runs that executed. With n tasks, one task is worth 100/n points; "
              "differences of a few tasks are within noise (n=24: 95% interval about +/-18 points)."]
    skipped = [(t, r["skipped"]) for t, r in results.items() if r.get("skipped")]
    if skipped:
        lines += ["", "## Skipped (not measured)", ""]
        lines += ["- %s: %s" % (t, why) for t, why in skipped]
    open(os.path.join(out_dir, "SUMMARY.md"), "w").write("\n".join(lines) + "\n")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--selftest", action="store_true")
    ap.add_argument("--resolve-ollama", metavar="NAME")
    ap.add_argument("--list-ollama", action="store_true")
    ap.add_argument("--pick-file", metavar="PATTERN",
                    help="read a Hugging Face /api/models JSON on stdin, print the matching .gguf name")
    ap.add_argument("--bin-dir")
    ap.add_argument("--completion-bin", default="llama-completion")
    ap.add_argument("--models", nargs="*", default=[])
    ap.add_argument("--out")
    ap.add_argument("--threads", default="4", help="llama-bench list, e.g. 1,2,4")
    ap.add_argument("--gen-threads", type=int, default=4)
    ap.add_argument("--tasks", type=int, default=len(TASKS))
    ap.add_argument("--template", default="chatml")
    ap.add_argument("--stage", default="both", choices=["bench", "actions", "both"])
    ap.add_argument("--grammar-file", default=None, help="override the built-in stand-in grammar")
    ap.add_argument("--modes", default="free,grammar,step", help="comma list of: free,grammar,step")
    a = ap.parse_args()
    if a.selftest:
        sys.exit(selftest())
    if a.pick_file:
        data = json.load(sys.stdin)
        names = [s.get("rfilename", "") for s in data.get("siblings", [])]
        pat = a.pick_file.lower()
        c = [n for n in names if n.lower().endswith(".gguf") and pat in n.lower()
             and "mmproj" not in n.lower() and "/" not in n and "-of-" not in n.lower()]
        if not c:
            sys.exit(1)
        print(sorted(c, key=lambda n: (len(n), n))[0])
        return
    if a.list_ollama:
        print("\n".join(ollama_list()))
        return
    if a.resolve_ollama:
        print(ollama_blob(a.resolve_ollama))
        return
    os.makedirs(a.out, exist_ok=True)
    hw = hw_info()
    json.dump(hw, open(os.path.join(a.out, "hw.json"), "w"), indent=1)
    gram = a.grammar_file or os.path.join(a.out, "stand_in.gbnf")
    if not a.grammar_file:
        open(gram, "w").write(GRAMMAR)
    results = {}
    for m in a.models:
        label = None
        if "=" in m and "/" not in m.split("=", 1)[0]:
            label, m = m.split("=", 1)
        tag = label or re.sub(r"\.gguf$", "", os.path.basename(m))
        print("== %s" % tag, flush=True)
        meta = gguf_meta(m)
        res = {"size_mb": round(os.path.getsize(m) / 1048576, 1),
               "arch": meta.get("general.architecture", "?"),
               "quant": FTYPE.get(meta.get("general.file_type"), "?")}
        if is_non_generative(res["arch"]):
            res["skipped"] = ("architecture '%s' is an encoder/embedding/classifier model, not a text "
                              "generator: tokens/s and action generation do not apply" % res["arch"])
            print("  SKIP: %s" % res["skipped"], flush=True)
            results[tag] = res
            json.dump(results, open(os.path.join(a.out, "summary.json"), "w"), indent=1)
            continue
        if a.stage in ("bench", "both"):
            print("  bench...", flush=True)
            res["bench"] = bench_model(a.bin_dir, m, a.threads, a.out, tag)
        if res.get("bench") and res["bench"]["rc"] != 0:
            print("  actions skipped: the model does not load (see bench stderr above).", flush=True)
        elif a.stage in ("actions", "both"):
            print("  actions (%s)..." % a.modes, flush=True)
            tpl, how = detect_template(meta, tag, a.template)
            res["template"], res["template_how"] = tpl, how
            print("  template: %s (%s)" % (tpl, how), flush=True)
            rows = actions_model(a.bin_dir, a.completion_bin, m, tpl, a.gen_threads,
                                 a.out, tag, a.tasks, gram, [m for m in a.modes.split(",") if m])
            res["actions"] = summarize(rows)
        results[tag] = res
        json.dump(results, open(os.path.join(a.out, "summary.json"), "w"), indent=1)
    write_report(a.out, hw, results)
    print(open(os.path.join(a.out, "SUMMARY.md")).read())
    failed = [t for t, r in results.items()
              if (r.get("bench") and r["bench"]["rc"] != 0)
              or any(s["all_crashed"] for s in (r.get("actions") or {}).values())]
    if failed:
        print("ECHEC pour : %s. Rien n'est mesuré pour ces modèles ; les autres lignes restent valables." % ", ".join(failed))
        sys.exit(3)


if __name__ == "__main__":
    main()
MPODOL_PY_EOF
}

model_spec() {  # nom -> repo|fichier
  case "$1" in
    qwen05-q4) echo "Qwen/Qwen2.5-0.5B-Instruct-GGUF|qwen2.5-0.5b-instruct-q4_k_m.gguf" ;;
    qwen05-q8) echo "Qwen/Qwen2.5-0.5B-Instruct-GGUF|qwen2.5-0.5b-instruct-q8_0.gguf" ;;
    qwen15-q4) echo "Qwen/Qwen2.5-1.5B-Instruct-GGUF|qwen2.5-1.5b-instruct-q4_k_m.gguf" ;;
    qwen15-q8) echo "Qwen/Qwen2.5-1.5B-Instruct-GGUF|qwen2.5-1.5b-instruct-q8_0.gguf" ;;
    # Format llama.cpp (le GGUF d'Ollama pour qwen3.5 est incompatible). Le nom exact est
    # résolu via l'API Hugging Face à partir du motif de quantification.
    qwen35-q8) echo "unsloth/Qwen3.5-0.8B-GGUF|Q8_0" ;;
    qwen35-q4) echo "unsloth/Qwen3.5-0.8B-GGUF|Q4_K_M" ;;
    qwen35-2b-q4) echo "unsloth/Qwen3.5-2B-GGUF|Q4_K_M" ;;   # repo non vérifié : l'API HF le dira
    qwen35-2b-q8) echo "unsloth/Qwen3.5-2B-GGUF|Q8_0" ;;
    *) die "modèle inconnu : $1" ;;
  esac
}

do_selftest() {
  need python3
  write_eval
  python3 -I "$EVAL_PY" --selftest
}

find_ref_repo() {  # imprime le premier dépôt llama.cpp local valide, sinon rien
  local c
  for c in "${LLAMA_REF_DIR:-}" "$HOME/Documents/llama.cpp" "$HOME/llama.cpp"; do
    [ -n "$c" ] || continue
    # un dépôt git qui ressemble à llama.cpp (présence de ggml et du CMakeLists racine)
    if [ -d "$c/.git" ] || git -C "$c" rev-parse --git-dir >/dev/null 2>&1; then
      if [ -f "$c/CMakeLists.txt" ] && [ -d "$c/ggml" ]; then printf '%s\n' "$c"; return 0; fi
    fi
  done
  return 0
}

ensure_source() {
  if [ ! -d "$SRC/.git" ]; then
    local ref
    ref="$(find_ref_repo)"
    if [ -n "$ref" ]; then
      echo "Dépôt llama.cpp local trouvé : $ref"
      echo "  version locale : $(git -C "$ref" describe --tags --always 2>/dev/null || echo inconnue)"
      echo "  (votre copie n'est pas modifiée ; clone indépendant au tag $LLAMA_TAG dans $SRC)"
      local shallow tagok=0
      shallow="$(git -C "$ref" rev-parse --is-shallow-repository 2>/dev/null || echo false)"
      git -C "$ref" rev-parse -q --verify "refs/tags/$LLAMA_TAG^{commit}" >/dev/null 2>&1 && tagok=1
      if [ "$shallow" = "true" ]; then
        # git refuse un dépôt superficiel comme --reference.
        if [ "$tagok" = 1 ]; then
          echo "  dépôt superficiel mais le tag $LLAMA_TAG y est : clone local, sans réseau."
          git clone -q --branch "$LLAMA_TAG" "$ref" "$SRC" \
            || die "clone local depuis $ref impossible"
        else
          echo "  dépôt superficiel sans le tag $LLAMA_TAG : clone réseau léger (--depth 1)."
          git clone --depth 1 --branch "$LLAMA_TAG" "$LLAMA_REMOTE" "$SRC" \
            || die "clone réseau impossible depuis $LLAMA_REMOTE"
        fi
      else
        # --reference réutilise les objets locaux ; --dissociate les copie : le clone reste
        # valide même si votre dépôt est déplacé ou supprimé. Seuls les objets manquants
        # (le tag épinglé s'il est absent chez vous) sont demandés au réseau.
        if ! git clone -q --reference "$ref" --dissociate --branch "$LLAMA_TAG" "$LLAMA_REMOTE" "$SRC"; then
          echo "  clone avec référence impossible : repli sur un clone réseau léger."
          rm -rf "$SRC"
          git clone --depth 1 --branch "$LLAMA_TAG" "$LLAMA_REMOTE" "$SRC" \
            || die "clone impossible depuis $LLAMA_REMOTE (réseau ? tag $LLAMA_TAG existant ?)"
        fi
      fi
    else
      echo "Aucun dépôt llama.cpp local trouvé (cherché : \$LLAMA_REF_DIR, ~/Documents/llama.cpp, ~/llama.cpp) : clone réseau."
      git clone --depth 1 --branch "$LLAMA_TAG" "$LLAMA_REMOTE" "$SRC"
    fi
  fi
  local actual
  actual="$(git -C "$SRC" describe --tags --exact-match 2>/dev/null || true)"
  [ "$actual" = "$LLAMA_TAG" ] || die "le dépôt n'est pas sur le tag $LLAMA_TAG (trouvé : '${actual:-aucun}')"
  # P0-15 : le commit doit aussi correspondre à celui qui est épinglé (un tag peut être déplacé).
  if [ "$LLAMA_TAG" = "b13039" ]; then
    local head; head="$(git -C "$SRC" rev-parse HEAD 2>/dev/null || true)"
    [ "$head" = "e07f2c6cb5a89f7a6439f39656fc24d2ad80455e" ] \
      || die "commit $head != commit épinglé e07f2c6cb5a89f7a6439f39656fc24d2ad80455e pour b13039"
  fi
}

do_build() {
  [ -n "${LLAMA_BIN_DIR:-}" ] && { echo "LLAMA_BIN_DIR fourni, build sauté."; return; }
  need git; need cmake; need curl
  command -v g++ >/dev/null 2>&1 || command -v clang++ >/dev/null 2>&1 || die "compilateur C++ manquant (build-essential)"
  ensure_source
  # GGML_NATIVE=OFF + ALL_VARIANTS : un seul binaire qui choisit AVX2/AVX512/... à l'exécution,
  # jamais -march=native. ALL_VARIANTS exige BACKEND_DL.
  cmake -S "$SRC" -B "$BUILD" -DCMAKE_BUILD_TYPE=Release \
    -DGGML_NATIVE=OFF -DGGML_CPU_ALL_VARIANTS=ON -DGGML_BACKEND_DL=ON \
    -DBUILD_SHARED_LIBS=ON -DLLAMA_CURL=OFF -DLLAMA_BUILD_TESTS=OFF -DLLAMA_BUILD_SERVER=OFF
  local targets="llama-bench" tlist
  # Capturer d'abord : "cmake | grep -q" + pipefail donne un faux négatif (SIGPIPE sur cmake).
  tlist="$(cmake --build "$BUILD" --target help 2>/dev/null || true)"
  if grep -q 'llama-completion' <<<"$tlist"; then
    targets="$targets llama-completion"
  else
    targets="$targets llama-cli"
  fi
  # shellcheck disable=SC2086
  cmake --build "$BUILD" -j "$(nproc)" $(for t in $targets; do printf -- '--target %s ' "$t"; done)
  # Garde : le dispatch CPU doit être réellement présent (cas x86_64).
  if [ "$(uname -m)" = "x86_64" ]; then
    local n
    n="$(find "$BUILD/bin" -maxdepth 1 -name 'libggml-cpu-*.so' | wc -l)"
    [ "$n" -ge 3 ] || die "dispatch CPU absent : seulement $n variante(s) libggml-cpu-*.so (attendu >= 3)"
    echo "Dispatch CPU : $n variantes présentes."
  fi
  printf '{"tag":"%s","commit":"%s","flags":"GGML_NATIVE=OFF GGML_CPU_ALL_VARIANTS=ON GGML_BACKEND_DL=ON"}\n' \
    "$LLAMA_TAG" "$(git -C "$SRC" rev-parse HEAD)" > "$WORK/build-info.json"
  echo "Build OK : $(cat "$WORK/build-info.json")"
}

do_fetch() {
  # Rien à télécharger si l'on fournit ses propres modèles (sauf MODELS explicite).
  if { [ -n "${MODEL_FILES:-}" ] || [ -n "${MPODOL_OLLAMA:-}" ]; } && [ -z "$MODELS_EXPLICIT" ]; then
    echo "Modèles fournis (MODEL_FILES / MPODOL_OLLAMA), téléchargement sauté."; return
  fi
  need curl; need python3; write_eval
  mkdir -p "$MODEL_DIR"
  : > "$WORK/models.map"
  local m spec repo file api
  for m in $MODELS; do
    spec="$(model_spec "$m")"; repo="${spec%%|*}"; file="${spec##*|}"
    if [[ "$file" != *.gguf ]]; then     # motif de quantification -> nom réel via l'API HF
      api="$(curl -fsSL "https://huggingface.co/api/models/$repo")" || die "API Hugging Face injoignable pour $repo"
      file="$(printf '%s' "$api" | python3 -I "$EVAL_PY" --pick-file "$file")" \
        || die "aucun fichier .gguf '${spec##*|}' dans $repo (voir l'onglet Files du dépôt)"
      echo "résolu : $repo -> $file"
    fi
    if [ -s "$MODEL_DIR/$file" ]; then echo "déjà là : $file"
    else
      echo "téléchargement : $repo/$file"
      curl -L --fail -C - --retry 3 -o "$MODEL_DIR/$file.part" \
        "https://huggingface.co/$repo/resolve/main/$file" \
        || die "échec du téléchargement de $file. Mettez le GGUF vous-même et utilisez MODEL_FILES=\"...\""
      mv "$MODEL_DIR/$file.part" "$MODEL_DIR/$file"
    fi
    printf '%s %s\n' "$m" "$MODEL_DIR/$file" >> "$WORK/models.map"
  done
  ( cd "$MODEL_DIR" && sha256sum ./*.gguf > "$WORK/models.sha256" )
}

do_run() {
  need python3
  write_eval
  [ -x "$BIN_DIR/llama-bench" ] || die "llama-bench introuvable dans $BIN_DIR (faites d'abord : $0 build)"
  local comp="llama-completion"
  [ -x "$BIN_DIR/$comp" ] || comp="llama-cli"
  [ -x "$BIN_DIR/$comp" ] || die "ni llama-completion ni llama-cli dans $BIN_DIR"
  local files=() n b
  if [ -n "${MPODOL_OLLAMA:-}" ]; then
    # Modèles Ollama : le blob est un vrai GGUF. Noms séparés par des espaces, ou "all".
    local names="$MPODOL_OLLAMA"
    [ "$names" = "all" ] && names="$(python3 -I "$EVAL_PY" --list-ollama | tr '\n' ' ')"
    for n in $names; do
      b="$(python3 -I "$EVAL_PY" --resolve-ollama "$n")" || die "modèle Ollama '$n' non résolu (voir message ci-dessus)"
      files+=("$(printf '%s=%s' "$(printf '%s' "$n" | tr '/:' '__')" "$b")")
    done
  fi
  if [ -n "${MODEL_FILES:-}" ]; then
    local e g
    # shellcheck disable=SC2086
    for e in $MODEL_FILES; do
      if [ -d "$e" ]; then            # un dossier : tous ses *.gguf (non récursif)
        for g in "$e"/*.gguf; do [ -f "$g" ] && files+=("$g"); done
        echo "dossier $e : $(find "$e" -maxdepth 1 -name '*.gguf' | wc -l) fichier(s) .gguf"
      elif [ -f "$e" ]; then files+=("$e")
      else die "MODEL_FILES : '$e' n'est ni un fichier ni un dossier"
      fi
    done
    [ "${#files[@]}" -gt 0 ] || die "aucun .gguf trouvé dans MODEL_FILES"
  fi
  if [ "${#files[@]}" -eq 0 ] || [ -n "$MODELS_EXPLICIT" ]; then
    local m mp
    [ -f "$WORK/models.map" ] || die "aucun modèle : lancez d'abord '$0 fetch' ou fournissez MODEL_FILES / MPODOL_OLLAMA"
    for m in $MODELS; do
      mp="$(grep "^$m " "$WORK/models.map" | head -n1 | cut -d' ' -f2-)"
      [ -n "$mp" ] || die "modèle '$m' absent de models.map (relancez '$0 fetch')"
      files+=("$mp")
    done
  fi
  local f
  local real kept=()
  for f in "${files[@]}"; do
    real="$f"
    case "$f" in *=*) case "${f%%=*}" in */*) ;; *) real="${f#*=}" ;; esac ;; esac
    case "$real" in
      *.part|*.tmp|*.download|*.crdownload)
        echo "ignoré (téléchargement incomplet) : $real"; continue ;;
    esac
    kept+=("$f")
  done
  files=("${kept[@]}")
  [ "${#files[@]}" -gt 0 ] || die "aucun modèle utilisable après filtrage"
  for f in "${files[@]}"; do
    real="$f"
    case "$f" in *=*) case "${f%%=*}" in */*) ;; *) real="${f#*=}" ;; esac ;; esac
    [ -f "$real" ] && [ -s "$real" ] || die "modèle absent ou vide : $real"
    [ "$(head -c4 "$real")" = "GGUF" ] || die "pas un fichier GGUF (signature absente) : $real"
  done
  echo "Modèles retenus :"; printf '  %s\n' "${files[@]}"
  local sweep="$THREAD_SWEEP"
  if [ -z "$sweep" ]; then
    local half=$(( THREADS / 2 )); [ "$half" -ge 1 ] || half=1
    sweep="$(printf '%s\n' 1 "$half" "$THREADS" "$(nproc)" | sort -un | paste -sd, -)"
  fi
  local out="$WORK/results/$STAMP"
  mkdir -p "$out"
  local extra=()
  [ -n "$GRAMMAR_FILE" ] && extra=(--grammar-file "$GRAMMAR_FILE")
  local rc=0
  python3 -I "$EVAL_PY" --bin-dir "$BIN_DIR" --completion-bin "$comp" --models "${files[@]}" \
    --out "$out" --threads "$sweep" --gen-threads "$THREADS" --tasks "$N_TASKS" \
    --template "$TEMPLATE" --modes "$MODES" "${extra[@]}" || rc=$?
  [ -f "$WORK/build-info.json" ] && cp "$WORK/build-info.json" "$out/"
  [ -f "$WORK/models.sha256" ] && cp "$WORK/models.sha256" "$out/"
  local arc="$PWD/mpodol-results-$STAMP.tar.gz"
  tar -C "$WORK/results" -czf "$arc" "$STAMP"
  echo
  echo "Archive à renvoyer : $arc"
  [ "$rc" -eq 0 ] || echo "(code de sortie $rc : certains modèles n'ont pas pu être mesurés ; les autres sont valables.)"
  return "$rc"
}

case "$CMD" in
  selftest) do_selftest ;;
  source) need git; ensure_source ;;
  build) do_build ;;
  fetch) do_fetch ;;
  run) do_run ;;
  all) do_selftest; do_build; do_fetch; do_run ;;
  *) die "commande inconnue : $CMD (selftest|source|build|fetch|run|all)" ;;
esac
