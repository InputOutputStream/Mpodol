# Open issues

Known gaps, unproven assumptions, and things deliberately left undone. Per
directive §4, nothing here is a reason to call a phase complete and quietly move
on — this file is where "we know it's broken" lives so it does not get
rediscovered as a surprise.

Read together with `.mpodol/history/` before starting work.
Status key: **OPEN** / **CLOSED** (with the attempt that closed it).

## Blocking Phase 0 proper

**P0-1 — OPEN. No model, no hardware, so none of Phase 0's three measurements
exist.** Phase 0 is defined by tokens/sec, RAM, and invalid-action rate on real
hardware. `huggingface.co` is outside this environment's egress allowlist, so no
GGUF weights can be fetched, and no ARM hardware is reachable. The instrument
that *produces* the invalid-action number exists; the number itself does not.
Unblocking needs either an allowlist entry for a weights host or weights supplied
out of band, plus a Pi to run on.

**Nothing in attempts 0002 or 0003 changes this.** The stub backend added in
attempt_0003 produces numbers, and those numbers describe the measurement rig,
not any model.

## Unproven correctness

**P0-2 — CLOSED (attempt_0002). Emitted GBNF is now checked by llama.cpp's own
parser.** `scripts/gbnf-validate.sh` drives llama.cpp's `test-gbnf-validator`
over `grammar::validation_corpus()`: 21 checks across six step shapes
(single-tool, multi-tool, shell-with-allowlist, file-write, unconstrained-path,
unconstrained-shell), asserting both that intended emissions are accepted and
that out-of-contract ones are refused. All 21 match.

Two things that make this worth trusting more than a green unit test:
- The validator returns exit code 0 regardless of verdict; the verdict is on
  stdout. A harness reading only the exit status would pass unconditionally, so
  the harness parses stdout and treats a missing verdict as failure.
- `--self-test` plants a known mismatch and asserts the harness reports it. A
  first hand-rolled attempt at this control silently passed because the corpus
  was regenerated underneath the doctored manifest — the self-test is in the
  script precisely so that trap cannot recur.

**P0-13 — OPEN (new, attempt_0002). Corpus coverage is enumerated, not
generated.** P0-2 validates the step shapes we happened to write down. A runbook
with, say, four path roots and an argv0 list of twelve could still emit a grammar
no one has checked. The stronger form is property-based: generate random
`Permit` configurations, emit, and assert llama.cpp parses every one and that
round-tripping a sampled emission validates. Cheap to add now that the harness
exists.

**P0-3 — OPEN, reduced. `grammar_admits_path()` is a proxy, not a GBNF engine.**
It encodes the structural property the generated path rule guarantees, so that
`semantic_rejects_traversal_that_grammar_admits` can assert both halves of its
claim. Now that P0-2 exists, the honest fix is to replace the proxy with a real
validator call in that one test; it is still a hand-written stand-in for the real
parser and will drift if the path rule changes shape.

## Known-insufficient security

**P0-4 — OPEN. Lexical path normalization cannot see symlinks.**
`normalize_lexical()` resolves `..` textually, which is necessary (the target may
not exist yet, and `canonicalize()` would hit the disk on every validation) but
**not sufficient**: a symlink at `/etc/mpodol/evil -> /etc/shadow` normalizes to
a path inside the permitted root and resolves outside it. Closing this belongs to
the runtime, which must open with `openat2(RESOLVE_BENEATH)` or `O_NOFOLLOW` per
component so the kernel enforces containment. **Until then, path roots are a
correctness guard, not a security boundary.** Documented in `validate.rs` at the
function itself, not only here.

**P0-5 — OPEN. TOCTOU between validation and execution.** Even with P0-4 fixed, a
path validated at time T can be replaced before it is opened at T+1. The runtime
must validate on the *file descriptor it actually uses*, not re-resolve the path.
Recorded before the sandbox exists so it is not retrofitted.

**P0-11 — CLOSED (attempt_0002). IPv6 host literals were mis-parsed.**
`check_url` stripped ports with `host.split(':').next()`, which returns `"["` for
`[::1]:8080`, so every IPv6 literal was compared against the allowlist as the
wrong string. Replaced with `bare_host()`, which handles the bracketed form and
rejects malformed brackets outright. Six tests, including the regression half
(IPv4/hostname behaviour unchanged) and the "fix didn't turn the allowlist into a
rubber stamp" case.

Found by external review reading the source, not by the 43 tests that were green
at the time.

## Grammar/parser agreement

**P0-12 — CLOSED (attempt_0002). Generated integer rules admitted leading
zeros.** `digit_alternatives` repeated `[0-9]` independently per position, so
`0050` was spellable; JSON forbids leading zeros and `parse_action` rejects it.
Multi-digit alternatives now start `[1-9]`; single-digit stays `[0-9]` so `0`
remains spellable.

The general rule this violated is worth keeping in view: **the grammar must be a
subset of what the parser accepts, never a superset.** A grammar broader than the
parser converts a sampling-time guarantee into a runtime rejection, which is
exactly the reliability GBNF was bought to provide. Pinned by
`grammar_output_parses_as_json` and by the reject half of the P0-2 corpus, which
now asserts llama.cpp itself refuses to spell `0050`.

## Not started / partially done

**P0-6 — OPEN. Rootless sandbox.** Directive §5 is explicit that retrofitting
rootless later touches permission assumptions everywhere. Nothing is written yet,
so nothing assumes root yet; when the runtime starts it starts rootless (user
namespaces + cgroup v2 delegation, no privileged Docker path on the Micro/Budget
tiers).

**P0-7 — PARTIAL. Failure cache: tier 0 done (attempt_0002), tiers 1 and 2
open.** Exact `args_fingerprint` retrieval with supersession, config flag
`failure_cache = off | tier0`, rebuildable from the event log. Tier 1
(`step_id`+`tool`+`code`) and tier 2 (vector similarity over a situation key) are
**not built on purpose**: `docs/failure-cache-design.md` §3 predicts most of the
value is in tier 0, and tier 2 costs an embedding model in the RAM budget of a
4 GB device. Build them when a measurement says tier 0 is insufficient.

**P0-14 — OPEN (new, attempt_0003). The on/off cache comparison has only been run
against a stub backend.** The numbers in `attempt_0003/result.md` validate that
the measurement mechanism works end to end. They say nothing about whether the
cache helps a real model, because the stub's repetition behaviour is scripted by
us — we decide how stubbornly it loops. Every risk in
`docs/failure-cache-design.md` §6 (over-caution, context starvation, false
retrieval, confabulated patterns) remains unmeasured, and all four require a real
model. Blocked behind P0-1.

**P0-16 — OPEN (new, attempt_0003). `repeated_error_rate` is blind to
parse-error loops.** The metric keys on `(step_id, args_fingerprint)`, and a
response that never parsed has no fingerprint, so it is skipped entirely. In the
`malformed_then_valid` scenario the rate reports `n/a` even though a parse error
occurred — and a model stuck emitting malformed JSON forever would report `n/a`
forever while looping hard.

Found by reading the measurement table, not by the tests, which asserted only on
the scenarios where a fingerprint exists. Fix: either count parse errors under a
hash of the normalized raw emission, or report a second rate alongside. Do not
fix by making the metric silently count them — the two loop types have different
causes (syntax vs. semantics) and tier 0 can only address one of them.

**P0-8 — PARTIAL. Repair loop done (attempt_0003); model layer, router,
device-tier detection, context summarization, pip/Docker distribution still
open.** Phases 1–3.

## Environment debt

**P0-9 — OPEN. rustc 1.75 from Ubuntu debs, no root.** See
`.mpodol/history/attempt_0001/baseline.md` and
`scripts/bootstrap-toolchain.sh`. Dependencies must stay 1.75-compatible.
Cross-compilation to `aarch64-unknown-linux-musl` (plan §6) has **not** been
attempted and will likely need more than these debs provide.

**P0-10 — OPEN. `panic = "abort"` in the release profile.** Correct for a small
static binary, but it means no unwinding, so in-process recovery from a panicked
action handler is impossible by construction. Fine while actions run
out-of-process in a sandbox; revisit if that ever stops being true.

**P0-15 — OPEN (new, attempt_0002). The vendored validator is built from
llama.cpp `master`, unpinned.** `scripts/vendor-gbnf-validator.sh` clones
`--depth 1 --branch master`, so the oracle can change under us between runs and a
GBNF dialect change would look like our regression. Pin to a tag and record the
commit once a release is chosen.

## attempt_0004 additions (partial attempt)

**P0-16 — fix implemented, NOT yet marked CLOSED.** `repeated_parse_error_rate` and `task_outcome` exist; planted-failure
output is in `.mpodol/history/attempt_0004/result.md`. Close it after the user reruns `cargo test` on their machine.

**P0-18 — OPEN (new). Grammar is a superset of the bench contract for paths.** The per-step grammar admits `/work/` and
`/work/a/../b`; only the validator refuses them (`forbid_dotdot`, `strictly_below_root`). Safe by design (validator is
independent) but costs a repair round per occurrence with a real model.

**P0-19 — OPEN (new). Differential corpus blind spot.** The real corpus never exercises `..`, bare root or a valid-looking
forbidden argv0; `fixtures/phase0-synthetic.jsonl` (40 hand-written rows) covers them. Labels come from the same Python oracle,
so an oracle bug would be mirrored. Not an independent check of the contract itself.

**Future (from directive Item 6b, not started):** page download needs HTTPS and SSRF protection (block private ranges).

**P0-15 — CLOSED (attempt_0004).** llama.cpp pinned to tag b13039 / commit e07f2c6cb5a89f7a6439f39656fc24d2ad80455e in one
place (`scripts/llama-pin.sh`); vendor script and bench script refuse any other tag or commit. Planted failure (tag moved to
another commit) refused, exit 1: see `.mpodol/history/attempt_0004/result.md`.

**P0-17 — CLOSED on this machine, ARM and i5-6200U dispatch still unobserved.** `scripts/check-cpu-dispatch.sh` fails a build
without `GGML_CPU_ALL_VARIANTS` (0 variants), passes the pinned build (14 variants, 14 libs, run reports a loaded CPU backend)
and fails when a variant lib is missing. Remaining: run `--built` on the budget x86_64 target to see `haswell`/`sse42` chosen.

## attempt_0004, Item 4 (sandbox)

**P0-4 — IMPLEMENTED at library level, runtime wiring OPEN.** `sandbox::fs::RootDir` (openat2 BENEATH + NO_MAGICLINKS, optional
NO_SYMLINKS). `normalize_lexical` now says in its doc comment that it is not the boundary. No runtime executor exists yet, so
nothing in the harness calls `RootDir`; whoever writes the executor must.

**P0-5 — IMPLEMENTED at library level.** After open, type/size/truncate/read/write act on the fd (FIFO refused, oversize
refused, write never follows a final symlink). Same wiring caveat.

**P0-6 — PARTIAL.** Built and tested: probe, fail-closed policy, namespaces, Landlock, rlimits, timeout cleanup. NOT built:
seccomp allowlist, read-only bind mounts, pivot_root. NOT exercised: cgroup v2 limits and `cgroup.kill` (no delegation here).
See `docs/sandbox.md`.

**P0-20 — OPEN (future option, not planned). microVM backend.** A KVM-based backend (e.g. Docker Sandboxes `sbx`) could host
runbooks that execute untrusted code. Not implemented: it is a separate product (needs KVM, Ubuntu 24.04+, `sbx login` whose
offline behaviour is unverified), takes 50 % of host RAM by default, and is disproportionate for `ls`/`cat`/`grep` steps on
4-8 GB machines. `SandboxBackend` is the seam where it would plug in.

**P0-21 — OPEN (new). Full-mode network test cannot tell its two layers apart** unless the interface-listing test is also run
(it is, `net_namespace_alone_hides_the_host_interfaces`). Landlock UDP is not blocked below ABI 10.

**Dependency added:** `libc = "=0.2.158"` (exact pin, builds on rustc 1.75) because syscall numbers, `O_*` flags and struct
layouts differ between x86_64 and aarch64 and a mistake there silently weakens a security boundary.

## attempt_0004: P0-6 remainder DEFERRED to Item 6 (decision recorded; Item 4 accepted as PARTIAL)

These four are deferred until the executor exists (Item 6), because without an executor they can only be tested on a test
harness, not on the real step path. Each lists the planted failure its test must catch **before** it counts as done.
**P0-4 / P0-5 stay "library only" until `RootDir` is called by the executor** (wiring is part of Item 6).

**P0-22 — OPEN. seccomp allowlist.** Minimal allowlist installed after Landlock, before `execvp`, default action
`KILL_PROCESS`. Planted failures (a test must fail if the filter is weakened): (1) a step runs a command that calls `ptrace` or
`mount` -> must die with SIGSYS; remove the filter and the test must fail. (2) a syscall on the allowlist's boundary
(`socket(AF_INET)` when the step forbids network) -> `EPERM`/SIGSYS. Allowlist must be built per architecture (x86_64 and
aarch64 numbers differ); probe already reports availability.

**P0-23 — OPEN. `pivot_root` into a minimal root.** The host `/` is currently visible (ungranted paths are denied only by
Landlock). Planted failure: a step reads `/proc/1/environ` or lists `/home`: must fail with ENOENT (path absent), not
EACCES (present but denied); run with the pivot disabled and the test must fail. Also remount `/proc` for the new pid namespace.

**P0-24 — OPEN. Read-only bind mounts for read-only roots.** Today read-only is Landlock only. Planted failure: with Landlock
write rights deliberately granted on a read-only root, the step must still get EROFS from the mount; remove the RO remount
and the test must fail. Note the flag-preservation pitfall (a remount in a user namespace fails with EPERM unless the locked
mount flags nosuid/nodev/noexec/atime are carried over: read them with `statvfs`).

**P0-25 — OPEN. cgroup v2 limits were never executed.** Code exists (`memory.max`, `pids.max`, `cgroup.kill`), untested here
(no delegation). Planted failures: with `pids.max` removed the fork-bomb test must fail as uid 0 as well (rlimit does not bind
root); with `memory.max` removed a memory hog must reach the cap in the wrong way (OOM-killed vs `MemoryError`): assert the
cgroup `memory.events` `oom_kill` counter. Needs a machine with cgroup v2 delegated to the user (`systemd-run --user --scope -p
Delegate=yes`).

## attempt_0004, Item 5 (provenance validation)

**P0-26 — OPEN. Flag errors escape a realistic runbook.** Under the *partial* configuration 17 of 71 wrong step rows are missed,
all flag errors: **10 added flags** (`ls` + `-l` x5, `grep` + `-i` x5: both flags are on the generic whitelist, so nothing says
they are wrong) and **7 dropped flags** (`ls -la` answered `ls -l` x7: only a `required` flag set can see a drop, and the
author must know the flag per step). The *full* configuration catches all 71 only because its rules are built from the
expected answer. Mitigation to evaluate: per-step fixed flag sets (`allowed == required`), which also makes the step
`llm: skip`-able.

**P0-27 — OPEN. Provenance is only as good as the origin of the inputs.** If the model itself produces the `equals_input`
values, the check is circular. The harness has no input-acquisition path yet (no executor, no form, no previous-step
observation plumbing). `done{summary}` (10 of 72 tasks) has no provenance at all in this corpus.

**P0-28 — OPEN. Grammar is not tightened by provenance rules.** `fixed`/`one_of` could compile to literals/alternatives so the
error becomes unsayable; `equals_input` needs the input at grammar-compile time. Not done: Item 5 asked for a second pass
independent of the grammar, which is what exists.

**P0-29 — OPEN (small). One corpus, 8 models, greedy decoding.** The 71 wrong step-mode rows are only **45 distinct
(task, answer) pairs** (measured): several models make the identical mistake on the same task. The caught/missed split is
therefore a split over 45 distinct errors, not 71 independent ones. Do not quote percentages from it as an error rate.

## attempt_0004, Item 6a result (executor wiring and sandbox remainder)

**P0-4 — CLOSED (x86_64, Linux 6.18).** `Executor` opens every runtime file through `sandbox::fs::RootDir`
(`openat2(RESOLVE_BENEATH|NO_MAGICLINKS|NO_SYMLINKS)` on a root dirfd). Attack tests through the executor
(`tests/executor_attacks.rs`): symlink out (the validator ACCEPTS the lexical path, the executor refuses it), symlinked
directory, write through a symlink, swap race **60000 iterations, 0 escapes**. Planted failure (executor opens the validated
path by name with `std::fs`): **5 of 8 tests fail and the race gives 39994 escapes in 60000.** The executor is the only code path
that touches the filesystem for an action; there is no other runtime file access.

**P0-5 — CLOSED (same evidence).** Type, size, truncate, read and write act on the fd (FIFO refused without hanging, oversize
refused, write never follows a final symlink).

**Remaining caveat for P0-4/5:** `agent::run_step` still only validates and logs `ActionExecuted`; no loop yet takes an accepted
action to `Executor::execute` and feeds the observation back (P0-33). The executor is complete and tested in isolation.

**P0-22 seccomp — CLOSED on x86_64.** Planted: `ptrace` added to the allowlist -> `ptrace must kill the process with SIGSYS`
(real process) and `dangerous_syscalls_are_fatal` (simulator) both fail; `CLONE_NEW_MASK=0` -> `clone_is_refused_only_with_namespace_flags`
fails. Control (seccomp off): ptrace returns 0, unshare/mount/io_uring_setup merely fail, no SIGSYS. **aarch64 table never
compiled (P0-31).**

**P0-23 pivot_root — CLOSED.** Planted: pivot off -> `/home must not exist inside the sandbox` fails. Control: without pivot the host
`/home`, `/root`, `/sys`... exist and `ls /home` answers "Permission denied" (Landlock) instead of "No such file or directory".
Own `/proc` shows 3 processes versus 68 on the host.

**P0-24 read-only bind mounts — CLOSED.** Landlock deliberately granted write on a read-only root; the mount alone answers EROFS and
the host file stays intact. Planted (remount skipped) -> `the mount must answer EROFS` fails. Control (mount off): the write succeeds.

**P0-25 cgroups — STILL OPEN.** `cgroup.rs` writes `memory.max`, `memory.swap.max`, `pids.max`, `cgroup.kill`; its file logic is unit-tested
against a plain directory (4 tests). The kernel enforcement was never exercised: this machine has no cgroup v2 delegation (the test
prints `SANDBOX-SKIP`). Planted failure to run once on a delegated machine: delete the `set_limits` call -> `cgroup_limits_are_enforced_by_the_kernel` must fail
(OOM kill counter and pids cap).

**P0-30 — OPEN (new). The inference process is not sandboxed.** `llama-completion` runs as the user with the filesystem visible.
Mitigations in place: pinned build (commit checked at start), GGUF sha256 verified against the lock, killed only through its pidfd.
Plan: run it under Landlock (model file, temp grammar, nothing else), no network, seccomp.

**P0-31 — OPEN (new). aarch64 unverified.** The seccomp table is built from the same `libc` constants but was never compiled or run;
`decide()` refuses `run_cmd` on architectures without a table, so the failure mode is "refuses", not "runs unfiltered".

**P0-32 — OPEN (new). The seccomp allowlist is validated only on a short list of commands** (see docs/sandbox.md). A legitimate command
that needs another syscall dies with SIGSYS. Widen by evidence, not by guess.

**P0-33 — OPEN (new). No task loop yet** that runs accept -> `Executor::execute` -> observation -> next step; and `shell_exec`,
`file_edit`, `http_fetch`, `search` are `Unsupported` in the executor. Item 6b (SearXNG `web_search`) is not started.

## attempt_0004, Item 6a follow-up

**P0-34 — CLOSED (reproduced and fixed). The user-namespace probe was a bare `unshare`.** On a machine where unshare succeeds but mounts are refused
(AppArmor's `apparmor_restrict_unprivileged_userns`), the probe said "available", the policy said `full`, and the step died in setup. The probe now
runs the real sequence in a throwaway child (shared code with `run_step`); on failure the policy gives `landlock-fallback` and the step runs.
Evidence in `.mpodol/history/attempt_0004/result.md` and `tests/sandbox_fallback_real.rs` (planted old probe: 2 of 3 fail). **Not verified on a real
AppArmor-restricted Ubuntu 24.04**: the failing stage was injected (mount -> EPERM), not observed there. Please run `scripts/check-sandbox.sh` on that machine.

**P0-33 — CLOSED for the bench-contract tools.** `task::run_task` takes accepted actions through the executor and feeds back observations; see result.md.
Still `Unsupported` in the executor: `shell_exec`, `file_edit`, `http_fetch`, `search`. Observed text deliberately does not become an input of a later step (P0-27).

**P0-35 — OPEN (new). Mpodol's prompt carries less than the bench prompt.** `scripts/smoke-real.sh` prints it: the bench's system prompt (v2) gives one
worked example per tool plus "Paths must start with /work/" and the allowed argv0 list; Mpodol's `CompletionRequest::render` lists only the permitted
tool NAMES and the step intent. The grammar and the validator still constrain the output, but the Phase 0 numbers were measured WITH those examples. Do not
compare a measurement made with Mpodol's prompt to the Phase 0 table until the prompt content is decided. No claim is made here about the effect on accuracy.

**P0-36 — OPEN (new). `smoke-real.sh` has only ever run against a mock binary and an invalid GGUF.** Its self-test passes (8 checks) and it fails loudly on
the real binary with a bad GGUF. Its behaviour with real weights (timing, `-no-cnv`, template choice on your models) is unobserved.
