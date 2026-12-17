#!/usr/bin/env bash
# Smoke test for YOUR machine: one bench task, one real GGUF, through Mpodol's LlamaCppBackend AND through the Python bench code
# (mpodol_eval.py), then every difference between the two is shown: argv, prompt, grammar, produced action.
#
#   MODEL=/path/model.gguf   [LLAMA_COMPLETION_BIN=/path/llama-completion] [TASK_ID=0] [THREADS=4] [OUT=dir] [STRICT=1] scripts/smoke-real.sh
#   MODEL_NAME=qwen3:0.6b    (instead of MODEL: picked from models.lock.json, found in your Ollama store, sha256 verified)
#   scripts/smoke-real.sh --self-test      plumbing check with a MOCK binary and a synthetic GGUF (no model is run)
#
# Three runs on the same task:
#   P  = Python bench code: its prompt, its stand-in grammar, its command line.
#   R1 = Rust backend FED P's exact prompt and grammar. Isolates the backend invocation: argv and action must equal P's.
#        Any difference here is a BUG in the backend (or non-determinism): the script exits 1.
#   R0 = Rust backend with Mpodol's own prompt and its own compiled grammar (what a real Mpodol run sends).
#        Its prompt and grammar are DIFFERENT from P's by design; the diffs are printed so you can read them. Informational.
# Honesty: one task, greedy decoding, seed 1. This is a plumbing and parity check, NOT a model evaluation.
set -u
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT" || exit 2
export PATH="$HOME/.local/rust/usr/bin:$PATH"; [ -d "$HOME/.local/rust/usr/lib/x86_64-linux-gnu" ] && export LD_LIBRARY_PATH="$HOME/.local/rust/usr/lib/x86_64-linux-gnu:$HOME/.local/rust/usr/lib:${LD_LIBRARY_PATH:-}"
PY="python3 $ROOT/scripts/smoke_py_side.py"
rs() { if [ -n "${SMOKE_RS:-}" ]; then "$SMOKE_RS" "$@"; else cargo run -q --example smoke_real -- "$@"; fi; }

if [ "${1:-}" = "--self-test" ]; then
    T="$(mktemp -d)"; fails=0
    ok()  { printf '  PASS  %s\n' "$1"; }
    bad() { printf '  FAIL  %s\n' "$1"; fails=$((fails+1)); }
    echo "MOCK PLUMBING CHECK: scripts/mock-llama-completion.sh and a synthetic GGUF are used. NO MODEL IS RUN, NO RESULT BELOW SAYS ANYTHING ABOUT A MODEL."
    $PY synthetic-gguf "$T/synthetic.gguf"
    $PY drift >"$T/drift.txt" 2>&1 && ok "drift check: smoke_py_side builds the command ev.actions_model builds" || { bad "drift check"; cat "$T/drift.txt"; }
    base=(env SMOKE_MOCK=1 MODEL="$T/synthetic.gguf" LLAMA_COMPLETION_BIN="$ROOT/scripts/mock-llama-completion.sh" MOCK_OUTPUT='{"tool":"read_file","args":{"path":"/work/notes.txt"}}' OUT="$T/n" "$0")
    "${base[@]}" >"$T/n.txt" 2>&1; rc=$?
    [ $rc -eq 0 ] && ok "normal run: backend parity holds (exit 0)" || { bad "normal run exit $rc"; sed 's/^/      /' "$T/n.txt" | tail -20; }
    grep -q "PROMPT DIFFERS" "$T/n.txt" && ok "the prompt difference (Mpodol vs bench) is reported" || bad "prompt difference not reported"
    grep -q "GRAMMAR DIFFERS" "$T/n.txt" && ok "the grammar difference is reported" || bad "grammar difference not reported"
    grep -q "BACKEND PARITY: PASS" "$T/n.txt" && ok "parity verdict printed" || bad "no parity verdict"
    # planted failures: the script must notice
    env SMOKE_PLANT_THREADS=9 SMOKE_MOCK=1 MODEL="$T/synthetic.gguf" LLAMA_COMPLETION_BIN="$ROOT/scripts/mock-llama-completion.sh" MOCK_OUTPUT='{"tool":"done","args":{"summary":"x"}}' OUT="$T/p1" "$0" >"$T/p1.txt" 2>&1; rc=$?
    { [ $rc -eq 1 ] && grep -q "ARGV DIFFERS" "$T/p1.txt"; } && ok "PLANTED different thread count on the Rust side -> ARGV DIFFERS, exit 1" || { bad "planted argv difference was not caught (exit $rc)"; tail -12 "$T/p1.txt"; }
    env SMOKE_RS_EXTRA_ENV='MOCK_OUTPUT={"tool":"done","args":{"summary":"other"}}' SMOKE_MOCK=1 MODEL="$T/synthetic.gguf" LLAMA_COMPLETION_BIN="$ROOT/scripts/mock-llama-completion.sh" MOCK_OUTPUT='{"tool":"done","args":{"summary":"x"}}' OUT="$T/p2" "$0" >"$T/p2.txt" 2>&1; rc=$?
    { [ $rc -eq 1 ] && grep -q "ACTION DIFFERS" "$T/p2.txt"; } && ok "PLANTED different action from the Rust side -> ACTION DIFFERS, exit 1" || { bad "planted action difference was not caught (exit $rc)"; tail -12 "$T/p2.txt"; }
    env MOCK_MODE=crash SMOKE_MOCK=1 MODEL="$T/synthetic.gguf" LLAMA_COMPLETION_BIN="$ROOT/scripts/mock-llama-completion.sh" OUT="$T/p3" "$0" >"$T/p3.txt" 2>&1; rc=$?
    { [ $rc -eq 2 ] && grep -q "NO PARITY VERDICT" "$T/p3.txt" && ! grep -q "BACKEND PARITY: PASS" "$T/p3.txt"; } && ok "PLANTED crash on BOTH sides -> NO PARITY VERDICT, exit 2 (two empty outputs are not a pass)" || { bad "both-sides-crash was reported as a pass or wrong exit ($rc)"; tail -12 "$T/p3.txt"; }
    echo; if [ $fails -eq 0 ]; then echo "self-test: PASS (mock; no model was run)"; rm -rf "$T"; exit 0; else echo "self-test: $fails FAILURE(S); files kept in $T"; exit 1; fi
fi

# ---------------------------------------------------------------------------------------------------------------- real run
BIN="${LLAMA_COMPLETION_BIN:-}"
if [ -z "$BIN" ]; then for c in "$ROOT/vendor/llama-build/bin/llama-completion" "$ROOT/build/bin/llama-completion" "$ROOT"/../*/build/bin/llama-completion; do [ -x "$c" ] && { BIN="$c"; break; }; done; fi
[ -n "$BIN" ] && [ -x "$BIN" ] || { echo "no llama-completion found. Set LLAMA_COMPLETION_BIN to a binary built at the pin (tag b13039, commit e07f2c6c...); scripts/mpodol-bench.sh builds one. Mpodol refuses any other build."; exit 2; }
MODEL_PATH="${MODEL:-}"
if [ -z "$MODEL_PATH" ] && [ -n "${MODEL_NAME:-}" ]; then MODEL_PATH="$(rs --resolve-only --name "$MODEL_NAME")" || { echo "could not resolve $MODEL_NAME from models.lock.json"; exit 2; }; fi
[ -n "$MODEL_PATH" ] && [ -f "$MODEL_PATH" ] || { echo "set MODEL=/path/to/model.gguf (or MODEL_NAME=<name in models.lock.json>)"; exit 2; }
TASK_ID="${TASK_ID:-0}"; THREADS="${THREADS:-4}"; OUT="${OUT:-$(mktemp -d /tmp/mpodol-smoke-XXXXXX)}"; mkdir -p "$OUT"
RS_THREADS="${SMOKE_PLANT_THREADS:-$THREADS}"   # SMOKE_PLANT_THREADS exists only so --self-test can plant a difference

if [ "${SMOKE_MOCK:-0}" = 1 ]; then echo "*** MOCK BINARY: plumbing only, no model is run ***"; fi
echo "binary : $BIN"; "$BIN" --version 2>&1 | head -2 | sed 's/^/         /'
echo "model  : $MODEL_PATH"
echo "task   : id $TASK_ID   threads $THREADS   out $OUT"
echo

$PY run --bin "$BIN" --model "$MODEL_PATH" --task-id "$TASK_ID" --threads "$THREADS" --out "$OUT/py" || { echo "python side failed"; exit 2; }
rs_run() { local d="$1"; shift; if [ -n "${SMOKE_RS_EXTRA_ENV:-}" ] && [ "$d" = "$OUT/rs-compat" ]; then env "$SMOKE_RS_EXTRA_ENV" ${SMOKE_RS:-cargo run -q --example smoke_real --} --bin "$BIN" --model "$MODEL_PATH" --task-json "$OUT/py/task.json" --threads "$RS_THREADS" --out "$d" "$@"; else rs --bin "$BIN" --model "$MODEL_PATH" --task-json "$OUT/py/task.json" --threads "$RS_THREADS" --out "$d" "$@"; fi; }
rs_run "$OUT/rs-compat" --prompt-file "$OUT/py/prompt.txt" --grammar-file "$OUT/py/grammar.gbnf" >/dev/null || { echo "rust side (compat run) failed"; exit 2; }
rs_run "$OUT/rs-native" >/dev/null || { echo "rust side (native run) failed"; exit 2; }

jget() { python3 -c "import json,sys;d=json.load(open(sys.argv[1]));print(d.get(sys.argv[2],''))" "$1" "$2"; }
rc=0; info=0
# A run that failed on either side gives NO parity verdict: two empty outputs are "identical" and must not read as a pass.
failed=0
side_ok() { # label dir rcfield
    local rcv; rcv="$(jget "$2/run.json" "$3")"
    if [ "$rcv" != "0" ] || [ ! -s "$2/output.txt" ]; then
        echo "RUN FAILED: $1 (exit ${rcv:-?}, output $( [ -s "$2/output.txt" ] && echo present || echo EMPTY ))"
        python3 -c "import json,sys;d=json.load(open(sys.argv[1]));[print('    '+str(l)) for l in (d.get('stderr_tail') or [])[::-1][:6]]" "$2/run.json" 2>/dev/null
        return 1
    fi; return 0
}
side_ok "Python (P)" "$OUT/py" rc || failed=1
side_ok "Rust fed Python's prompt and grammar (R1)" "$OUT/rs-compat" exit_code || failed=1
if [ $failed -eq 1 ]; then echo; echo "NO PARITY VERDICT: at least one side did not produce an action (a bad GGUF, a build that cannot load it, a crash, a timeout). Nothing to compare. Files: $OUT"; exit 2; fi
side_ok "Rust with Mpodol's own prompt and grammar (R0)" "$OUT/rs-native" exit_code || echo "(R0 failed on its own; parity of R1 against P is still judged below)"
echo; echo "task text      : $(python3 -c "import json;print(json.load(open('$OUT/py/task.json'))['instruction'])")"
echo "expected       : $(python3 -c "import json;d=json.load(open('$OUT/py/task.json'));print(d['expected_tool'],json.dumps(d['expected_args'],ensure_ascii=False))")"
echo "backend label  : $(jget "$OUT/rs-native/run.json" label)"
echo "prompt format  : $(jget "$OUT/rs-native/run.json" template)  ($(jget "$OUT/rs-native/run.json" template_how))"
echo "Python picked  : $(jget "$OUT/py/run.json" template)  ($(jget "$OUT/py/run.json" template_how))"

echo; echo "== BACKEND PARITY: Rust fed Python's exact prompt and grammar (R1) vs Python (P) =="
if diff -u "$OUT/py/argv.json" "$OUT/rs-compat/argv.json" >"$OUT/argv.diff"; then echo "argv           : identical ($(python3 -c "import json;print(len(json.load(open('$OUT/py/argv.json'))))") args)"; else echo "ARGV DIFFERS:"; sed 's/^/    /' "$OUT/argv.diff"; rc=1; fi
if cmp -s "$OUT/py/output.txt" "$OUT/rs-compat/output.txt"; then echo "action         : identical"; else echo "ACTION DIFFERS (same prompt, same grammar, greedy, seed 1):"; echo "    python : $(cat "$OUT/py/output.txt")"; echo "    rust   : $(cat "$OUT/rs-compat/output.txt")"; rc=1; fi
[ $rc -eq 0 ] && echo "BACKEND PARITY: PASS" || echo "BACKEND PARITY: FAIL (exit 1)"

echo; echo "== MPODOL'S OWN PROMPT AND GRAMMAR (R0) vs the bench's (P): differences by design, shown in full =="
if diff -u "$OUT/py/prompt.txt" "$OUT/rs-native/prompt.txt" >"$OUT/prompt.diff"; then echo "prompt         : identical"; else echo "PROMPT DIFFERS ($(wc -l <"$OUT/prompt.diff") diff lines; full file: $OUT/prompt.diff)"; sed 's/^/    /' "$OUT/prompt.diff" | head -60; info=1; fi
if diff -u "$OUT/py/grammar.gbnf" "$OUT/rs-native/grammar.gbnf" >"$OUT/grammar.diff"; then echo "grammar        : identical"; else echo; echo "GRAMMAR DIFFERS ($(wc -l <"$OUT/grammar.diff") diff lines; full file: $OUT/grammar.diff). Textual difference is expected (different generator); both should accept the same actions."; sed 's/^/    /' "$OUT/grammar.diff" | head -60; info=1; fi
if diff -u "$OUT/py/argv.json" "$OUT/rs-native/argv.json" >"$OUT/argv-native.diff"; then echo "argv (native)  : identical to Python's"; else echo "argv (native)  : differs from Python's:"; sed 's/^/    /' "$OUT/argv-native.diff"; info=1; fi
if cmp -s "$OUT/py/output.txt" "$OUT/rs-native/output.txt"; then echo "action (native): identical to Python's"; else echo "action (native): differs from Python's (expected when the prompt differs):"; echo "    python : $(cat "$OUT/py/output.txt")"; echo "    rust   : $(cat "$OUT/rs-native/output.txt")"; info=1; fi

echo; echo "== what each run produced =="
printf '  Python (P)         : %s\n' "$(cat "$OUT/py/output.txt")"
printf '  Rust, bench input  : %s\n' "$(cat "$OUT/rs-compat/output.txt")"
printf '  Rust, Mpodol input : %s\n' "$(cat "$OUT/rs-native/output.txt")"
echo "  Rust verdict (Mpodol input): $(jget "$OUT/rs-native/run.json" verdict)"
echo "  Python oracle on its own output: $(python3 -c "import json;s=json.load(open('$OUT/py/run.json'))['score'];print('l0=%s l1=%s l2=%s reason=%s'%(s['l0'],s['l1'],s['l2'],s['reason']))")"
echo "  Rust run: exit $(jget "$OUT/rs-native/run.json" exit_code), $(jget "$OUT/rs-native/run.json" gen_tps) tok/s, peak RSS $(jget "$OUT/rs-native/run.json" peak_rss_kb) KB"
echo
echo "NOTE: one task, greedy decoding, seed 1. This checks plumbing and parity. It is NOT a model evaluation and says nothing about accuracy."
[ "${SMOKE_MOCK:-0}" = 1 ] && echo "NOTE: the binary was a MOCK; the 'actions' above are scripted text, not model output."
echo "files: $OUT"
[ "${STRICT:-0}" = 1 ] && [ $info -eq 1 ] && { echo "STRICT=1: informational differences count as failure"; rc=1; }
exit $rc
