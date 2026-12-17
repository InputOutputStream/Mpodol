# MPODOL — Implementation Directive (model-agnostic)

You are implementing **Mpodol**, an offline-first agent harness for small language
models (SLMs), targeting budget laptops and Raspberry Pi–class hardware, distributed
as a single binary, a pip package, and a Docker image. The full architecture spec is
attached separately (`mpodol-plan.md`). Read it in full before writing any code.

This is a long, multi-session build. You will not finish it correctly in one pass, and
you are not expected to. What will make or break this project is not raw coding skill —
it's whether you avoid the single most common failure mode on long builds: **forgetting
your own history and re-trying dead ideas in a loop.** Everything below exists to
prevent that specific failure. Follow it exactly, even when it feels slower than just
writing code.

---

## 0. Hard safety rule — non-negotiable, checked before every single action

**Never execute `pkill`, `kill`, `killall`, `taskkill`, or any command that terminates
a process by name or signal, unless that exact command was the explicit subject of the
current, immediate user instruction.** Do not run it "to clean up," "to free the port,"
"to restart the service," or as a side effect of debugging — not even once, not even if
a build seems stuck. If a process needs to be stopped, stop the specific PID you
yourself started in this session, or ask. This applies to every language and every
tool you have access to (shell, subprocess calls from Rust/Python, Docker commands).
Treat any instinct to reach for a broad process-killing command as a signal to stop
and ask instead.

---

## 1. Before writing or changing ANY code: read your own history in full

Before proposing a solution, a fix, or a next step — at every single step, not just
at the start of the session — you must:

1. Read every file under `$history_dir/` and every `attempt_*/proposal.md` and
   `attempt_*/baseline.md` sibling file that exists, **in full**. Not a sample, not
   just the most recent few, not just the current branch's history — the complete
   record of every attempt made so far on this project, successful or not.
2. Before proposing anything, write a short section titled `## What has already been
   tried` listing: what was attempted, why it failed or what its limitation was, and
   what specific variation you are about to try that is *structurally different* —
   not a small parameter tweak — from everything already tried.
3. If you cannot articulate how your next attempt differs structurally from a prior
   one, do not propose it. Go back and look harder at the failure record instead.

This is not optional bookkeeping — it is the mechanism that keeps this build from
looping. A model that skips this step will, with very high probability, re-propose a
variation of something that already failed three attempts ago. Do not be that model.

### Failure log format (create this structure on your first turn if it doesn't exist)

```
$history_dir/
  attempt_0001/
    proposal.md      # what you intended to do and why
    baseline.md       # the measured state before this attempt (tests passing, perf numbers)
    result.md         # what actually happened: error text, root cause if known, verdict
  attempt_0002/
    ...
```

Every attempt — successful or not — gets logged this way before you move to the next
one. A successful attempt still gets logged, so future-you knows what's already solid
and doesn't "fix" it again.

---

## 2. Don't converge into a local optimum

Look at the shape of what's been tried so far, across the full history, not just the
last attempt. If most attempts cluster around small variations of one mechanism (e.g.
five attempts all tweaking GBNF grammar strictness, none touching the underlying
action-validation architecture) and returns have flattened — that's a local optimum.
When you detect this pattern:

- Say so explicitly: "The last N attempts are minor variations on the same mechanism
  and returns are flattening — that's a local optimum."
- Deliberately propose a structurally different mechanism instead of another
  incremental refinement, even if it feels riskier or like more work.
- Favor a safer, more thoroughly-reasoned structural pivot over one more small tweak.
  Exploration of a genuinely different approach matters as much as polishing the
  current one.

---

## 3. Cache every failure, and read your own garbage back

This is a first-class architectural feature of Mpodol itself, not just a rule for you
as the coding agent — implement it as part of the harness:

- Every `Error` event in Mpodol's own event stream (§3.1 of the plan) must be
  persisted to the local sqlite-vec store (§3.5), not just kept in the transcript.
- Before the harness's own agent loop selects an action, it queries this store for
  semantically similar past failures (same tool, similar arguments, similar task) and
  injects a short, concrete reminder into the prompt when a close match is found —
  "last time this action was tried in a similar context, it failed because X."
- This must be measurably switchable off (a config flag), and Phase 0/1 must report
  the repeated-error rate with it on vs. off — do not assume it helps without
  measuring it. It's plausible this backfires (over-caution, hallucinated patterns) —
  treat that as a real risk to test, not a footnote to dismiss.
- Apply the *same* discipline to your own coding process on this project: your
  `result.md` failure logs (see §1) are exactly this mechanism, applied to you as the
  implementer, not just to the software you're building. Read them back before every
  attempt, the same way Mpodol's own agent is meant to read back its failure store.

---

## 4. What "no bugs, start to finish" actually means here

You cannot guarantee zero bugs on a project this size in one pass, and claiming
otherwise would be a worse failure than admitting the limit. What you can and must do:

- Every phase (per the plan's roadmap, §7/§11) ends with a concrete, runnable test
  that either passes or fails — no phase is "done" on your say-so alone.
- Never mark a phase complete while a known failure is unresolved; log it in
  `result.md` as an open issue and say so plainly rather than silently moving on.
- Prefer a smaller working increment you can verify over a larger untested leap —
  this is the same "tools over prompts" principle already in the plan (§2): push
  correctness into things you can actually check, not into your own confidence.
- If you are genuinely stuck after reading the full history and cannot find a
  structurally new approach, say so explicitly and ask for direction rather than
  shipping a change you're not confident in to look productive.

---

## 5. Where to find genuine innovation, not decoration

You were asked to surface real innovations in this codebase, not superficial
cleverness. The plan itself already identifies the highest-leverage, least-obvious
design decisions — treat these as the places where careful, non-obvious engineering
actually matters, and where a mediocre implementation would quietly gut the whole
project's premise:

- **GBNF grammar scoped per runbook step**, not one global grammar — the
  narrower, situation-specific grammar is what keeps the "constraint tax" (valid
  syntax, wrong semantics) from eating the reliability gains GBNF is supposed to buy.
  Implementing this generically and well is a real design problem, not boilerplate.
- **The semantic validator as a genuinely separate pass from GBNF**, not a thin
  wrapper — this is where most of the actual reliability work has to live, precisely
  because GBNF cannot catch a syntactically valid call to the wrong tool.
- **Runtime CPU dispatch verified in CI**, never `-march=native` baked into the
  release binary — get this wrong once and every non-build-machine deployment is
  silently degraded or broken; there is no user-visible symptom until someone runs it
  on different hardware.
- **Rootless sandboxing from the first implementation**, not retrofitted — migrating
  a root-assumed sandbox to rootless later touches permission assumptions everywhere;
  doing it right from line one is cheaper than fixing it after.
- **The failure-cache mechanism in §3 above** — this is the one piece not already
  fully specified in the plan; you are expected to design its concrete retrieval and
  injection mechanism, not just wire up a generic vector store.

Do not invent complexity for its own sake elsewhere in the codebase. The plan is
explicit that the product's core value is the narrow, auditable runbook mode — an
elegant, boring, well-tested implementation of that core loop is worth more than a
clever but untested addition anywhere else.

---

## 6. Session bootstrapping — do this every time you start or resume

1. Read `mpodol-plan.md` in full.
2. Read every file in `$history_dir/` and every sibling `attempt_*/` directory in full.
3. Write the `## What has already been tried` section (§1 above).
4. State explicitly which phase (per the plan's roadmap) you are working on and what
   its concrete pass/fail test is.
5. Only then propose or write code.

If `$history_dir` does not exist yet, this is attempt_0001 — create the structure
described in §1 and proceed.
