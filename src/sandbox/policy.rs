//! Fail-closed decision. Never silently run unsandboxed; name the missing capability.
use super::caps::SandboxCaps;

#[derive(Debug, Clone, Copy, Default)]
pub struct Needs {
    /// Executes a command (run_cmd).
    pub exec: bool,
    /// The command must not reach the network.
    pub no_net: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// user + mount + pid (+net) namespaces and Landlock.
    Full,
    /// Namespaces only (no Landlock): file confinement of children rests on mounts alone, which this version does not build.
    /// Refused for exec; listed so the report can say why.
    NamespacesOnly,
    /// Landlock only (user namespaces blocked, e.g. AppArmor on Ubuntu 24.04+). Network denied via Landlock TCP rules (ABI >= 4).
    LandlockFallback,
    /// Named degraded mode: file reads and writes go through the in-process openat2 boundary; no command execution.
    NoExec,
    /// Nothing safe is possible (no openat2).
    Refuse,
}
impl Mode {
    pub fn as_str(&self) -> &'static str {
        match self { Mode::Full => "full", Mode::NamespacesOnly => "namespaces-only", Mode::LandlockFallback => "landlock-fallback", Mode::NoExec => "degraded-no-exec", Mode::Refuse => "refuse" }
    }
}

#[derive(Debug, Clone)]
pub struct Decision {
    pub mode: Mode,
    pub allowed: bool,
    /// Capabilities that are missing and why the request cannot be fully isolated.
    pub missing: Vec<String>,
    /// One line for the event stream and the user-visible output. Always set when `mode != Full`.
    pub notice: Option<String>,
}

pub fn decide(caps: &SandboxCaps, needs: Needs) -> Decision {
    let mut missing = vec![];
    if !caps.openat2.ok() {
        missing.push(format!("openat2: {}", caps.openat2.detail()));
        return Decision { mode: Mode::Refuse, allowed: false, notice: Some(format!("REFUSED: no safe file access ({})", missing[0])), missing };
    }
    let abi = caps.landlock_abi.unwrap_or(0);
    let ll_ok = caps.landlock.ok() && (!needs.no_net || abi >= 4);
    let mode = match (caps.userns.ok(), caps.landlock.ok()) {
        (true, true) => Mode::Full,
        (false, true) => Mode::LandlockFallback,
        (true, false) => Mode::NamespacesOnly,
        (false, false) => Mode::NoExec,
    };
    if !caps.userns.ok() { missing.push(format!("userns: {}", caps.userns.detail())); }
    if !caps.landlock.ok() { missing.push(format!("landlock: {}", caps.landlock.detail())); }
    if !needs.exec {
        // Reads/writes go through RootDir (openat2); no child process.
        let notice = if mode == Mode::Full { None } else { Some(format!("degraded isolation ({}): in-process openat2 boundary only; missing: {}", mode.as_str(), missing.join("; "))) };
        return Decision { mode: if mode == Mode::Full { Mode::Full } else { Mode::NoExec }, allowed: true, missing, notice };
    }
    // Command execution also needs the seccomp allowlist (P0-22): without it a command could call ptrace, mount, io_uring...
    if !caps.seccomp.ok() || !super::seccomp::arch_supported() {
        let why = if !caps.seccomp.ok() { format!("seccomp: {}", caps.seccomp.detail()) } else { "seccomp: no allowlist table for this CPU architecture (x86_64 and aarch64 only)".to_string() };
        missing.push(why.clone());
        return Decision { mode, allowed: false, notice: Some(format!("REFUSED run_cmd: {}", why)), missing };
    }
    // Command execution.
    let refuse = |why: String, mut missing: Vec<String>| { missing.push(why.clone()); Decision { mode, allowed: false, notice: Some(format!("REFUSED run_cmd: {}", why)), missing } };
    match mode {
        Mode::Full => Decision { mode, allowed: true, missing, notice: None },
        Mode::LandlockFallback if ll_ok => Decision { mode, allowed: true, notice: Some("user namespaces blocked: using Landlock-only fallback (no pid namespace, no mount namespace)".into()), missing },
        Mode::LandlockFallback => refuse(format!("network must be denied but Landlock ABI {} < 4 cannot deny TCP and user namespaces (for a net namespace) are unavailable", abi), missing),
        Mode::NamespacesOnly => refuse("Landlock is missing, so file access of the child cannot be restricted".into(), missing),
        _ => refuse("neither user namespaces nor Landlock is available, so the command cannot be isolated".into(), missing),
    }
}

impl Decision {
    /// The event to append to the stream whenever the decision is not plain `Full`.
    pub fn to_event(&self, step_id: &str) -> Option<crate::event::EventKind> {
        self.notice.as_ref().map(|n| crate::event::EventKind::IsolationNotice {
            step_id: step_id.to_string(), mode: self.mode.as_str().to_string(), missing: self.missing.clone(), notice: n.clone(),
        })
    }
}
