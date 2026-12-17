# Fixtures: real small-model outputs (Phase 0)

`phase0-real-outputs.jsonl`: 1728 lines = 8 models x 3 modes x 72 tasks, produced on 2026-12-08/09 with
llama.cpp b13039, temperature 0, seed 1, prompt v2 (see `docs/phase0-baseline.md`). Each line:

`model, arch, quant, template, mode, task_id, instruction, expected_tool, expected_args, raw, l0, l1, l2, reason, flags`

- `raw` is the exact stdout of `llama-completion`, including the trailing ` [end of text]` marker that the
  backend must strip (rule: remove the marker, trim whitespace).
- Oracle labels come from `scripts/mpodol_eval.py` (`score()`), verified against the shipped scorer when the file was built:
  - `l0` = the output is exactly one JSON object (no markdown fence, no prose before it, nothing after it; text after
    the object gives `reason = trailing_text`, `l0 = false`). Changed in attempt_0004: before, trailing text was allowed
    and only flagged; 13 rows moved from `arg_keys`/`shape` to `trailing_text`, no `l1`/`l2` value changed.
  - `l1` = l0 and the object passes the validator of the stand-in contract below.
  - `l2` = l1 and equals the expected action (`expected_tool`, `expected_args`; `null` args = tool only).
  - `reason` = `ok`, `fenced`, `trailing_text`, `not_json`, `bad_json`, `think_leak`, `shape`, `unknown_tool`, `arg_keys`, `path`, `argv0`, `argv_type`, `type`.

## The stand-in contract (what l1 means)

Action = `{"tool": T, "args": {...}}` with exactly those two keys. Tools and exact arg keys:
`read_file{path}`, `list_dir{path}`, `write_file{path,content}`, `run_cmd{argv}`, `done{summary}`.
Paths: string, start with `/work/`, longer than `/work/`, no `..` path component, no NUL.
`argv`: 1 to 7 strings, first element in {ls, cat, grep, wc, head}. `content`, `summary`: strings.

Differential test the repo must have: express this contract as a runbook fixture, run every `raw` through the Rust
backend-output cleanup + `parse_action` + validator, and require agreement with `l0` and `l1` on all 1728 rows.
Any disagreement is either a Rust bug or a documented, deliberate difference (list them in `result.md`).
