# Provenance-aware validation (Item 5)

Phase 0 showed that once the grammar removes format errors, the remaining errors are **fidelity** errors: `"Hello World"` for
`"hello world"`, `grep` operands swapped, a flag added or dropped. A schema check cannot see them. A runbook step can now say
where an argument's value comes from; `provenance::validate_provenance` (second pass, independent of the grammar) enforces it.
`validate_with_inputs` = existing `validate` (structure + bounds) then provenance. `run_step` keeps its signature;
`run_step_with_inputs` takes the inputs.

## Rules (`Permit.rules`, argument name -> list of rules; all must hold)

| rule | JSON | meaning |
|---|---|---|
| `fixed` | `{"kind":"fixed","value":"/work/note.txt"}` | exactly this literal (a list for `argv`) |
| `equals_input` | `{"kind":"equals_input","input":"note_text"}` | byte-for-byte equal to the named runbook/task input |
| `one_of` | `{"kind":"one_of","values":["a","b"]}` | one of these strings |
| `allowed_flags` | `{"kind":"allowed_flags","allowed":["-n","-i"],"required":["-n"]}` | `argv`: flags present must be allowed; required ones must be present; `-la` = `-l` `-a` |
| `operand_order` | `{"kind":"operand_order","operands":[{"input":"pattern"},{"literal":"/work/app.log"}]}` | `argv`: the non-flag elements after argv0 are exactly these, in order |

Step field `"llm": "skip"` (default `"call"`): lint requires one permitted tool whose every argument is determined (a `fixed`
or `equals_input` rule; for `argv`: one `argv0_allow`, `allowed_flags` with `allowed == required`, and `operand_order`). The
harness then builds the action (`synthesize_action`), runs both validator passes on it and never calls the backend.
Rejections carry concrete hints that quote the exact expected value or order, and go through the normal repair loop.

## What it does on the corpus (576 step-mode rows; 505 correct, 71 wrong; `tests/provenance_corpus.rs`)

Inputs and rules are built from each task's `expected_args`. Baseline = no rules. Partial = path/content/operands bound,
flags only checked against one generic whitelist (`-l -a -h -n -c -w -i -v -r`, written before looking at results).
Full = also the exact flag set required (**an upper bound: the runbook knows the answer**).

| error kind | rows | baseline | partial | full |
|---|---|---|---|---|
| content_case | 4 | 0 | 4 | 4 |
| content_invented | 33 | 0 | 33 | 33 |
| swapped_operands | 7 | 0 | 7 | 7 |
| dropped_operand | 7 | 0 | 7 | 7 |
| mutated_operand | 2 | 0 | 2 | 2 |
| added_flag | 11 | 0 | 1 | 11 |
| dropped_flag | 7 | 0 | 0 | 7 |
| **total caught** | 71 | 0 | **54** | **71** |
| correct rows wrongly rejected | 505 | 0 | **0** | **0** |

## `llm: skip` finding (72 stand-in tasks)

Under *partial* declarations 43 of 72 tasks need no model (all 15 `read_file`, 14 `list_dir`, 14 `write_file`); under *full*,
62 (adds the 19 `run_cmd`). The 10 `done` tasks always need one (free-text summary; the corpus gives them no expected value).
**Read this carefully:** it is true only if the inputs (path, text) reach the harness from somewhere other than the model.
In this corpus the model's whole job was transcribing values out of the instruction; if a model extracts the inputs, then
checks them against the same model's extraction, nothing is verified. Inputs must come from a form, a previous observation or
the operator.

## Not done / limits
The grammar is not tightened by these rules (a `fixed` or `one_of` argument could be compiled to literals so the error cannot
be emitted at all; `equals_input` would need the input at compile time). Unknown-flag arguments that take a value (`-n 5`)
are modelled as an operand `5`. `-al` and `-la` are treated as equal (none occurred in the corpus). Short-flag clusters assume
letters only.
