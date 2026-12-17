#!/bin/sh
# P0-6 check for YOUR machine: prints the SandboxCaps probe, then runs every attack case that can run here.
#   (sandbox_fs, sandbox_backend, sandbox_layers, executor_attacks)
#   symlink escape, '..' through a symlinked dir, swap race (zero escapes required; a naive check-then-open implementation
#   is raced as a control), fork bomb vs pids cap, memory hog vs memory cap, seccomp (ptrace/unshare/mount/io_uring killed; each with a control that shows the layer is what stops it), pivot_root (host paths absent), read-only mounts, cgroup limits (skipped unless delegated), network when forbidden (net namespace and
#   Landlock TCP rule, proven separately), files outside the roots, read-only root, timeout kill, fail-closed refusal.
# Cases that need a capability this machine lacks print `SANDBOX-SKIP: reason`; the count is printed at the end.
# Run as a NORMAL USER (not root): the fork-bomb case is skipped for root without cgroup v2.
# Exit 0 = every case that could run passed. Needs the Rust toolchain (see scripts/bootstrap-toolchain.sh).
set -u
cd "$(dirname "$0")/.."
echo "== sandbox probe =="
cargo run -q --example sandbox_caps || exit 2
echo
echo "== attack cases =="
LOG="$(mktemp)"
cargo test --test sandbox_fs --test sandbox_backend --test sandbox_layers --test sandbox_fallback_real --test executor_attacks --test task_loop -- --nocapture --test-threads=1 2>&1 | tee "$LOG" | grep -E "^test |SANDBOX-SKIP|iterations|fork bomb|memory hog|interfaces|test result"
RC=$?
FAILED=$(grep -c "FAILED" "$LOG" || true); SKIPS=$(grep -c "SANDBOX-SKIP" "$LOG" || true); PASSED=$(grep -c "\.\.\. ok$\|ok$" "$LOG" || true)
echo
echo "summary: failed=$FAILED skipped-cases=$SKIPS"
[ "$(id -u)" = 0 ] && echo "NOTE: running as root: results are less representative of an unprivileged user."
grep -q "naive check-then-open: .* 0 escapes" "$LOG" && echo "NOTE: the naive-race control did not lose the race on this run (not evidence either way)."
rm -f "$LOG"
[ "$FAILED" = 0 ]
