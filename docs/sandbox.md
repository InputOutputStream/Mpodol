# Sandbox (P0-6) and the executor — state after Item 6a

Linux only, rootless, fail closed. Code: `src/sandbox/`, `src/executor.rs`. Check on your machine: `scripts/check-sandbox.sh`
(run as a normal user). Design rules: every layer has a test that **fails when the layer is weakened** and, where the layer
changes observable behaviour, an **ablation control** (the same attack with the layer off must succeed or behave differently).

| layer | where | status |
|---|---|---|
| capability probe: **userns = the real sequence (unshare, id maps, private mounts, pid-ns fork, minimal root, `pivot_root`) run in a throwaway child**, plus Landlock ABI, cgroup v2 delegation, openat2, seccomp | `caps.rs`, `backend.rs` | built, tested (failure injected, not observed on AppArmor) |
| fail-closed policy: `full`, `landlock-fallback`, `degraded-no-exec`, `refuse`; `IsolationNotice` events; exec also needs seccomp | `policy.rs` | built, tested |
| file boundary: `openat2(RESOLVE_BENEATH\|NO_MAGICLINKS[\|NO_SYMLINKS])` on a root dirfd, then fd-only checks (P0-4, P0-5) | `fs.rs` | built, tested, **wired into the executor** |
| executor: validates both passes itself, then `RootDir` for files and a `SandboxBackend` for `run_cmd` | `executor.rs` | built, attack-tested |
| user + mount + pid (+net) namespaces, `no_new_privs` | `backend.rs` | built, tested |
| `pivot_root` into a minimal tmpfs root (usr/bin/lib*, `ld.so.*`, 4 `/dev` nodes, own `/proc`, private `/tmp`, the step roots at their own path): host paths are **absent** (ENOENT), not denied (P0-23) | `backend.rs` | built, tested with control |
| read-only bind mounts for read-only roots and system dirs, locked flags carried over via `statvfs` (P0-24) | `backend.rs` | built, tested with control |
| Landlock: second layer; the whole confinement when user namespaces are blocked; TCP denied from ABI 4 | `landlock.rs` | built, tested (ABI 7 only) |
| seccomp allowlist, default KILL_PROCESS; `clone` refused with CLONE_NEW\*, `clone3` -> ENOSYS, `socket` by family (P0-22) | `seccomp.rs` | built; filter logic tested exhaustively with a cBPF simulator; real processes tested with control; **x86_64 only** |
| limits: cgroup v2 `memory.max`/`swap`/`pids.max`/`cgroup.kill` when delegated, else rlimits + wall-clock kill | `cgroup.rs`, `backend.rs` | rlimit path tested; cgroup file logic unit-tested; **cgroup ENFORCEMENT never run** (P0-25) |

## What an outcome tells you
`StepOutcome.layers` lists what was applied; `not_applied` lists what the design calls for but was not applied (e.g. in the
Landlock-only fallback, or when an option was switched off in a test). `notes` lists best-effort pieces that failed (e.g. `/proc`
could not be mounted). A signal death is reported as the signal (the pid-namespace waiter re-raises it).

## Modes
`full` = userns + Landlock (+ seccomp). `landlock-fallback` = the real namespace sequence fails (e.g. Ubuntu 24.04 AppArmor lets `unshare` succeed and refuses the mounts): no pid/mount/net
namespace, no pivot_root, no bind mounts; network denied by Landlock TCP rules (refused if ABI < 4 and the step forbids network).
`degraded-no-exec` = file access through the openat2 boundary only, `run_cmd` refused. `refuse` = no openat2, nothing runs.

## Known limits, stated plainly
- **Inside `full` the sandbox cannot `ls /`** (Landlock grants no read on `/` itself, deliberately); presence is probed with `[ -e ]`.
- A path root under `/tmp` is refused with pivot_root (the staging tmpfs hides it). Use another location.
- `/proc` is mounted best-effort; if it fails the step runs without it and `notes` says so.
- No `/etc/passwd`, `/etc/nsswitch.conf`, locale or timezone data inside: programs that need them fail.
- The seccomp allowlist was validated on `ls cat grep wc head sh sleep touch mkdir mv rm python3` only. A command needing another
  syscall dies with SIGSYS (visible as signal 31). `ioctl` is allowed in full; `AF_NETLINK` sockets are allowed (glibc needs them;
  the net namespace confines them); `memfd_create` is not allowed.
- `RLIMIT_NPROC` counts every process of the real uid and does not bind root; `RLIMIT_AS` is virtual memory, not RSS. Both are
  only the fallback when cgroup v2 is not delegated.
- UDP is not blocked by Landlock below ABI 10; the net namespace blocks it in `full`.
- The argv operands of `run_cmd` are **not** path-checked by the validator; the sandbox is what confines them (tested).
- The inference process (`llama-completion`) is **not** sandboxed (open-issues P0-30).
- Not exercised: aarch64 (seccomp table never compiled), Landlock ABI < 4, kernels < 5.13, a real Ubuntu 24.04 AppArmor block
  (simulated by capability override), cgroup v2 enforcement.
