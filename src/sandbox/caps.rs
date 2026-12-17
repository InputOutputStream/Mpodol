//! Capability probe. Every field says *why* it is missing, because a refusal must name the missing capability.
use std::ffi::CString;
use std::fs;

pub const SYS_OPENAT2: libc::c_long = 437; // same number on x86_64 and aarch64
pub const SYS_LANDLOCK_CREATE_RULESET: libc::c_long = 444;
pub const SYS_LANDLOCK_ADD_RULE: libc::c_long = 445;
pub const SYS_LANDLOCK_RESTRICT_SELF: libc::c_long = 446;
const LANDLOCK_CREATE_RULESET_VERSION: libc::c_ulong = 1 << 0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cap {
    Available(String),
    Missing(String),
}
impl Cap {
    pub fn ok(&self) -> bool {
        matches!(self, Cap::Available(_))
    }
    pub fn detail(&self) -> &str {
        match self {
            Cap::Available(s) | Cap::Missing(s) => s,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SandboxCaps {
    pub userns: Cap,
    pub landlock: Cap,
    pub landlock_abi: Option<u32>,
    pub cgroup_v2: Cap,
    pub openat2: Cap,
    pub seccomp: Cap,
}

impl SandboxCaps {
    pub fn report(&self) -> String {
        let l = |n: &str, c: &Cap| format!("  {:<12} {:<9} {}\n", n, if c.ok() { "available" } else { "MISSING" }, c.detail());
        let mut s = String::from("SandboxCaps:\n");
        s += &l("userns", &self.userns);
        s += &l("landlock", &self.landlock);
        s += &l("cgroup_v2", &self.cgroup_v2);
        s += &l("openat2", &self.openat2);
        s += &l("seccomp", &self.seccomp);
        s
    }
}

pub fn probe() -> SandboxCaps {
    let (landlock, abi) = probe_landlock();
    SandboxCaps {
        userns: probe_userns(),
        landlock,
        landlock_abi: abi,
        cgroup_v2: probe_cgroup_v2(),
        openat2: probe_openat2(),
        seccomp: probe_seccomp(),
    }
}

fn read_trim(p: &str) -> Option<String> {
    fs::read_to_string(p).ok().map(|s| s.trim().to_string())
}

fn probe_userns() -> Cap {
    if let Some(v) = read_trim("/proc/sys/user/max_user_namespaces") {
        if v == "0" {
            return Cap::Missing("/proc/sys/user/max_user_namespaces is 0".into());
        }
    }
    let aa = read_trim("/proc/sys/kernel/apparmor_restrict_unprivileged_userns");
    // A bare unshare(CLONE_NEWUSER) is NOT evidence: with AppArmor's restriction it succeeds and the mounts that follow are
    // refused. Run the real sequence in a throwaway child (its own mount namespace; nothing reaches the host).
    match super::backend::probe_namespace_sequence() {
        Ok(()) => Cap::Available(format!("the real sequence works in a throwaway child (user+mount+pid+net namespaces, id maps, private mounts, tmpfs, bind mounts, pivot_root){}",
            aa.map(|v| format!("; apparmor_restrict_unprivileged_userns={}", v)).unwrap_or_default())),
        Err(stage) => Cap::Missing(format!("namespace setup fails at: {}{}; Landlock-only fallback applies",
            stage, match aa.as_deref() { Some("1") => " (kernel.apparmor_restrict_unprivileged_userns=1: AppArmor restricts unprivileged user namespaces, Ubuntu 24.04+)", _ => "" })),
    }
}

fn probe_landlock() -> (Cap, Option<u32>) {
    let r = unsafe { libc::syscall(SYS_LANDLOCK_CREATE_RULESET, std::ptr::null::<u8>(), 0usize, LANDLOCK_CREATE_RULESET_VERSION) };
    if r >= 0 {
        (Cap::Available(format!("ABI {}", r)), Some(r as u32))
    } else {
        let e = std::io::Error::last_os_error();
        let why = match e.raw_os_error() {
            Some(libc::ENOSYS) => "kernel has no Landlock (needs >= 5.13)".to_string(),
            Some(libc::EOPNOTSUPP) => "Landlock compiled in but disabled at boot (lsm= parameter)".to_string(),
            _ => format!("landlock_create_ruleset: {}", e),
        };
        (Cap::Missing(why), None)
    }
}

fn probe_openat2() -> Cap {
    #[repr(C)]
    struct How { flags: u64, mode: u64, resolve: u64 }
    let how = How { flags: (libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC) as u64, mode: 0, resolve: 0x08 /*BENEATH*/ };
    let p = CString::new(".").unwrap();
    let fd = unsafe { libc::syscall(SYS_OPENAT2, libc::AT_FDCWD, p.as_ptr(), &how as *const How, std::mem::size_of::<How>()) };
    if fd >= 0 {
        unsafe { libc::close(fd as i32) };
        Cap::Available("openat2 with RESOLVE_BENEATH works".into())
    } else {
        Cap::Missing(format!("openat2: {} (needs kernel >= 5.6)", std::io::Error::last_os_error()))
    }
}

fn probe_seccomp() -> Cap {
    let r = unsafe { libc::prctl(libc::PR_GET_SECCOMP) };
    if r >= 0 { Cap::Available(format!("PR_GET_SECCOMP -> {} (filters can be installed; NOT used yet, see docs/sandbox.md)", r)) } else { Cap::Missing(format!("PR_GET_SECCOMP: {}", std::io::Error::last_os_error())) }
}

/// cgroup v2 *delegated to this user*: our own cgroup directory is writable and offers memory and pids controllers.
/// Hybrid systems mount v2 at /sys/fs/cgroup/unified.
pub fn probe_cgroup_v2() -> Cap {
    let own = match read_trim("/proc/self/cgroup").and_then(|s| s.lines().find(|l| l.starts_with("0::")).map(|l| l[3..].to_string())) {
        Some(p) => p,
        None => return Cap::Missing("no cgroup v2 entry (0::) in /proc/self/cgroup (cgroup v1 or hybrid without v2 membership)".into()),
    };
    for mnt in ["/sys/fs/cgroup", "/sys/fs/cgroup/unified"] {
        let dir = format!("{}{}", mnt, if own == "/" { "" } else { &own });
        let ctl = match read_trim(&format!("{}/cgroup.controllers", dir)) { Some(c) => c, None => continue };
        let c = CString::new(dir.clone()).unwrap();
        if unsafe { libc::access(c.as_ptr(), libc::W_OK) } != 0 {
            return Cap::Missing(format!("{} is not writable by this user: cgroup not delegated", dir));
        }
        let have: Vec<&str> = ctl.split_whitespace().collect();
        let miss: Vec<&str> = ["memory", "pids"].iter().copied().filter(|n| !have.contains(n)).collect();
        if !miss.is_empty() {
            return Cap::Missing(format!("{} lacks controllers {:?} (has: {})", dir, miss, ctl));
        }
        return Cap::Available(format!("{} writable, controllers: {}", dir, ctl));
    }
    Cap::Missing("cgroup v2 not mounted at /sys/fs/cgroup".into())
}
