# Phase 0 baseline (frozen, standalone)

Status: **frozen**. Nothing below is to be re-measured unless the gate version changes (see "Gate").

## What was measured, and how

- Machine: Intel Core i5-6200U (2 cores / 4 threads, AVX2, no AVX512), 19.9 GB RAM, governor `powersave`,
  Linux, not virtualized. A budget-laptop proxy. No ARM measurement exists; ARM is now secondary (possible mobile later), budget x86_64 Linux PCs are the primary target.
- Runtime: llama.cpp tag **b13039**, commit `e07f2c6cb5a89f7a6439f39656fc24d2ad80455e`, built with
  `GGML_NATIVE=OFF GGML_CPU_ALL_VARIANTS=ON GGML_BACKEND_DL=ON` (14 CPU variants, selected at run time),
  built successfully on this machine. Binaries used: `llama-bench`, `llama-completion`.
- Harness: `scripts/mpodol-bench.sh` (stand-in 5-tool action contract, prompt v2, task set v2 = 72 tasks,
  temperature 0, seed 1, context 2048, 80 new tokens max, one sample per task).
- Modes: `free` (no constraint), `grammar` (GBNF, all five tools reachable), `step` (GBNF, only the expected
  tool reachable, i.e. what a runbook step does). Scoring is strict: no markdown fences, no coercion.
- Chat formats come from each GGUF's own embedded template (chatml, llama3, deepseek-coder approximate);
  reasoning models get a pre-closed empty `<think></think>` block (0 reasoning leaks in 144 Qwen3.5 outputs).

## Results (72 tasks; 95 % interval about +/-8 points at 85-90 %)

Correct % by mode; "free*" = free mode if a markdown fence around a valid action is stripped.
Speed is generation tokens/s at the best thread count of one run and is noisy (+/-30 % between runs).

| model | quant | file MB | step | grammar | free | free* | tg t/s | peak RSS MB |
|---|---|---|---|---|---|---|---|---|
| qwen2.5-coder_1.5b | Q4_K_M | 940 | 94.4 | 91.7 | 0.0 | 80.6 | 16.8 | 1592 |
| qwen3_0.6b | Q4_K_M | 498 | 86.1 | 83.3 | 76.4 | 76.4 | 26.4 | 791 |
| llama3.2_1b | Q8_0 | 1260 | 90.3 | 68.1 | 61.1 | 62.5 | 10.8 | 1356 |
| qwen2.5-0.5b-instruct-q8_0 | Q8_0 | 644 | 90.3 | 70.8 | 34.7 | 52.8 | 23.5 | 717 |
| deepseek-coder_1.3b | Q4_0 | 740 | 87.5 | 83.3 | 33.3 | 37.5 | 20.2 | 1481 |
| tev1_0.8b | Q8_0 | 795 | 86.1 | 63.9 | 50.0 | 50.0 | 17.3 | 904 |
| Qwen3.5-0.8B-Q4_K_M | Q4_K_M | 508 | 83.3 | 65.3 | 59.7 | 59.7 | 19.5 | 775 |
| Qwen3.5-0.8B-Q8_0 | Q8_0 | 774 | 83.3 | 63.9 | 43.1 | 43.1 | 14.4 | 904 |

Grammar mode: 0 % syntax or validator failures for every model.

## Not measured (deliberately dropped)

`SmolLM-135M` (8.3 % with grammar) and `LFM2.5-1.2B distilled` (37.5 %): clearly weaker; `tinyllama` (70.8 % with
grammar, 24 tasks only): no advantage over the shortlist; `gpt2-small`: a base model, never run;
`laya` (`modern-bert` encoder: not a text generator; a possible tool-selection classifier, untested),
`functiongemma` (Ollama's GGUF has vocabulary 262144 where llama.cpp expects 262146: needs a llama.cpp-format
GGUF), Qwen3.5-0.8B as an Ollama blob (arch `qwen35` `rope.dimension_sections` length 3 vs 4: use the
Hugging Face llama.cpp-format GGUF).

## Candidate shortlist (to proceed with)

1. **qwen2.5-coder:1.5b** (Q4_K_M, 940 MB file, about 1.7 GB RSS): quality reference, 94.4 % in step mode.
2. **qwen3:0.6b** (Q4_K_M, 498 MB, about 1.0 GB RSS): small and fast tier; the only small model that is usable
   without a grammar (76.4 % free, 0 % syntax-invalid).
3. **llama3.2:1b** (Q8_0, 1.26 GB) *or* **qwen2.5-0.5b-instruct** (Q8_0, 644 MB): one of the two as a variant
   (90.3 % each in step mode). Llama is a second model family (tokenizer, template) for robustness checks.
Tracked, not prioritised: Qwen3.5-0.8B (83.3 % in step mode, lowest of the shortlist candidates).

## What the numbers say, and do not say

1. Constrained decoding removes format errors (0 %) but not wrong choices: with all tools reachable, models
   pick the wrong tool 3-28 % of the time; with one tool reachable (step), the tool is right by construction
   and 83-94 % of whole actions are correct. This supports runbook mode (the harness decides which tool);
   it says nothing about free exploration mode.
2. The residual step-mode errors (71 over 8 models) are fidelity errors, not understanding errors: 37 on the
   content of writes (case change, invented text, extra words), 34 on arguments (swapped `grep` operands,
   added or dropped flags). They are real errors, not mislabeled tasks.
3. The benchmark is saturated for step mode: 52 of 72 tasks are never failed by any model. It is a **gate**
   (excludes unusable models), not a ranking instrument.
4. Not established: multi-step behaviour, repair after a validator rejection, repeated-error loops with a real
   model, variance across seeds or paraphrases, ARM (secondary), speed under a `performance` governor,
   Q4 vs Q8 vs F16 for the same model, the real Mpodol per-step grammar and validator.

## Gate (admission test for future models), version 1

A model is admitted if, in the pinned llama.cpp (b13039 or the pin in force): it loads, produces 0 crashes over
the 72 tasks, and reaches at least 80 % correct in `step` mode. Admission records, in a lock file, the GGUF
sha256, quantization, embedded chat template and its detected format, and the three mode scores. The prompt, task
set and scoring are frozen at "gate v1": changing any of them creates gate v2. Note (attempt_0004): the oracle's `l0` was tightened to refuse text after the object; re-scoring the 1728 stored outputs changes 13 `l0`/`reason` values and **no** `l1`/`l2`, so every score in the table above is unchanged and gate v1 admissions stand (recomputed from stored raw outputs, not re-measured) and requires re-measuring the
admitted models. Speed is not an admission criterion until measured under a `performance` governor with repeats.

## Files

- `scripts/mpodol-bench.sh` and `scripts/mpodol_eval.py` (reference scorer; the shell script embeds the same code)
- `fixtures/phase0-tasks.json`, `fixtures/phase0-real-outputs.jsonl` (1728 real outputs with oracle labels),
  `fixtures/README.md`
