//! Rootless, fail-closed sandbox (P0-6) with the file boundary of P0-4/P0-5. Linux only.
//!
//! Layers (see docs/sandbox.md): `caps` probes what the kernel offers; `policy` decides, failing closed, what may run;
//! `fs` is the in-process file boundary (openat2 + fd-only); `landlock` and `backend` confine child processes.
pub mod backend;
pub mod caps;
pub mod cgroup;
pub mod fs;
pub mod landlock;
pub mod policy;
pub mod seccomp;

pub use backend::{Limits, NamespaceBackend, Root, SandboxBackend, SandboxError, SandboxOptions, StepOutcome, StepSpec};
pub use caps::{probe, Cap, SandboxCaps};
pub use fs::{FsError, RootDir};
pub use policy::{decide, Decision, Mode, Needs};
