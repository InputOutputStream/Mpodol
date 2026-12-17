# Measuring with Mpodol's real grammar (Item 6a)

`scripts/mpodol-bench.sh` measures small models on the 72 stand-in tasks. By default its `grammar` mode uses a **hand-written
stand-in grammar** (Python). To measure with the grammar **Mpodol itself generates**, dump it and pass it in:

```sh
# 1. the pinned build must exist (the script builds llama.cpp at b13039 / e07f2c6c... for you), then:
cargo run -q --example dump_grammar -- any-action --runbook runbooks/bench-actions.json > bench.gbnf
cargo run -q --example dump_grammar -- --list --runbook runbooks/bench-actions.json      # step ids

# 2. run the bench with it (only the `grammar` mode uses GRAMMAR_FILE):
GRAMMAR_FILE=$PWD/bench.gbnf MODES=grammar N_TASKS=72 ./scripts/mpodol-bench.sh run
```

What this does and does not measure:

- `any-action` is the runbook step that permits all five stand-in tools, i.e. the same reachability as the bench's `grammar`
  mode. The result is directly comparable with the `grammar` column of `docs/phase0-baseline.md` and shows whether the Rust
  grammar behaves like the Python stand-in on real models (expected: 0 % syntax or validator failures, same tool-choice errors).
- `step` mode keeps using the bench's own per-tool stand-in step grammars; `GRAMMAR_FILE` does not replace them. To get a
  Rust-generated per-tool grammar, dump a runbook step that permits one tool and run it as the `grammar` mode against the tasks
  of that tool only.
- A grammar for Mpodol's own vocabulary (`file_read`, `shell_exec`, ...) scores 0 % on these tasks, which use `read_file`,
  `run_cmd`, ...: use `runbooks/bench-actions.json`, not the example service-restart runbook.
- The grammar was checked against llama.cpp's own GBNF parser at the pin (`scripts/gbnf-validate.sh`, corpus case
  `bench_run_cmd_argv`): valid actions accepted, `argv0` outside the allowlist and unknown tools refused.

## Using the backend from code

```rust
let lock = ModelLock::load(Path::new("models.lock.json"))?;
let model = resolve(&lock, "qwen3:0.6b", &ModelSearch::from_env(), Verify::Full)?; // by NAME; file located by rule; sha256 checked
let cfg = LlamaCppConfig::new(PathBuf::from(".../llama-completion"), model);
let mut backend = LlamaCppBackend::new(cfg)?;   // refuses a binary that is not commit e07f2c6
// backend.label() == "llama.cpp b13039 | <sha256 first 8> | Q4_K_M"; is_real_model() == true
```

Model files: `source: "ollama"` is read from the Ollama store (nothing is downloaded or modified); `source: "file"` must be
`<MPODOL_MODELS_DIR>/<name>.gguf` exactly. A hash that differs from the lock is an error, not a warning.
Tests run against `scripts/mock-llama-completion.sh`; every mock label starts with `mock:` and `is_real_model()` is false.
**No number measured through the mock says anything about a model.**

## Smoke test on a real machine (`scripts/smoke-real.sh`)
```sh
MODEL=/path/to/model.gguf LLAMA_COMPLETION_BIN=/path/to/pinned/llama-completion scripts/smoke-real.sh
MODEL_NAME=qwen3:0.6b scripts/smoke-real.sh          # from models.lock.json, found in your Ollama store, sha256 verified
scripts/smoke-real.sh --self-test                     # mock binary + synthetic GGUF: plumbing only, no model
```
One bench task, three runs: **P** (Python bench code: its prompt, its stand-in grammar, its command line), **R1** (the Rust backend fed
P's exact prompt and grammar: argv and action must equal P's, otherwise the script exits 1) and **R0** (the Rust backend with Mpodol's
own prompt and compiled grammar: the prompt and grammar diffs are printed in full). A run that fails on either side gives
`NO PARITY VERDICT` (exit 2): two empty outputs are not a pass. `smoke_py_side.py drift` proves the Python helper builds the same
command as `mpodol_eval.actions_model`. **One task, greedy decoding: a plumbing and parity check, never a model evaluation.**
