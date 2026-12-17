//! `SandboxBackend` and its one implementation, `NamespaceBackend`.
//!
//! A microVM backend (e.g. Docker Sandboxes `sbx`, KVM-based) is a possible FUTURE option for runbooks that execute
//! untrusted code. It is deliberately NOT implemented: see docs/open-issues.md (P0-20) for the reasons.
use super::caps::{self, SandboxCaps};
use super::cgroup::{self, Cgroup};
use super::landlock::{self, FsRule};
use super::policy::{decide, Decision, Mode, Needs};
use super::seccomp;
use std::ffi::CString;
use std::io::{self, Read};
use std::os::fd::FromRawFd;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct Root { pub path: String, pub writable: bool }

#[derive(Debug, Clone)]
pub struct Limits {
    pub memory_bytes: u64,
    pub max_pids: u64,
    pub cpu_seconds: u64,
    pub wall_ms: u64,
    pub output_cap: usize,
}
impl Default for Limits {
    fn default() -> Self { Limits { memory_bytes: 512 << 20, max_pids: 64, cpu_seconds: 30, wall_ms: 10_000, output_cap: 64 << 10 } }
}

#[derive(Debug, Clone)]
pub struct StepSpec { pub argv: Vec<String>, pub roots: Vec<Root>, pub allow_net: bool, pub limits: Limits }

#[derive(Debug)]
pub struct StepOutcome {
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
    pub mode: Mode,
    /// Layers actually applied to the child.
    pub layers: Vec<String>,
    /// Layers the design calls for that this version does NOT apply. Printed, never hidden.
    pub not_applied: Vec<&'static str>,
    pub notice: Option<String>,
    /// Best-effort setup steps that did not work (e.g. /proc could not be mounted). Never silent.
    pub notes: Vec<String>,
    /// `oom_kill` counter of the step's cgroup (cgroup v2 only; read just before the group is removed).
    pub cgroup_oom_kills: Option<u64>,
}

#[derive(Debug)]
pub enum SandboxError { Refused(Decision), Setup(String), Spawn(io::Error) }
impl std::fmt::Display for SandboxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SandboxError::Refused(d) => write!(f, "{}", d.notice.clone().unwrap_or_else(|| "refused".into())),
            SandboxError::Setup(s) => write!(f, "sandbox setup failed: {}", s),
            SandboxError::Spawn(e) => write!(f, "spawn failed: {}", e),
        }
    }
}
impl std::error::Error for SandboxError {}

pub trait SandboxBackend {
    fn name(&self) -> &'static str;
    fn probe(&self) -> SandboxCaps;
    fn run_step(&self, spec: &StepSpec) -> Result<StepOutcome, SandboxError>;
    /// Kill everything in a cgroup this backend created (cgroup.kill, falling back to killing each pid in cgroup.procs).
    fn kill_own_cgroup(&self, cgroup_dir: &str) -> io::Result<()>;
}

/// Which layers to apply. Production uses `new()` (everything on). Switching one off exists so that tests can show the
/// layer itself is what stops an attack (an "ablation control"), never to make a run easier.
#[derive(Debug, Clone, Copy)]
pub struct SandboxOptions {
    /// seccomp allowlist (P0-22).
    pub seccomp: bool,
    /// pivot_root into a minimal root: the host filesystem is absent, not merely denied (P0-23). Needs user namespaces.
    pub pivot_root: bool,
    /// read-only bind mounts for read-only roots and system dirs (P0-24). Needs user namespaces.
    pub ro_bind: bool,
    /// Landlock grants only read access to read-only roots. `false` grants write everywhere, so the mount layer must hold alone.
    pub landlock_ro_roots: bool,
}
impl Default for SandboxOptions { fn default() -> Self { SandboxOptions { seccomp: true, pivot_root: true, ro_bind: true, landlock_ro_roots: true } } }

pub struct NamespaceBackend { caps: SandboxCaps, opts: SandboxOptions }
impl NamespaceBackend {
    pub fn new() -> Self { NamespaceBackend { caps: caps::probe(), opts: SandboxOptions::default() } }
    pub fn with_caps(caps: SandboxCaps) -> Self { NamespaceBackend { caps, opts: SandboxOptions::default() } }
    pub fn with_options(caps: SandboxCaps, opts: SandboxOptions) -> Self { NamespaceBackend { caps, opts } }
}
impl Default for NamespaceBackend { fn default() -> Self { Self::new() } }

fn cstr(s: &str) -> CString { CString::new(s.replace('\0', "")).unwrap() }

/// Write a small string to a path using raw syscalls (usable in the forked child).
unsafe fn write_path(path: &str, data: &str) -> bool {
    let c = cstr(path);
    let fd = libc::open(c.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
    if fd < 0 { return false; }
    let n = libc::write(fd, data.as_ptr() as *const _, data.len());
    libc::close(fd);
    n == data.len() as isize
}

// ---- mount helpers (child only) ---------------------------------------------------------------------------------------
unsafe fn mnt(src: &str, dst: &str, fstype: Option<&str>, flags: libc::c_ulong, data: Option<&str>) -> bool {
    let (s, d) = (cstr(src), cstr(dst));
    let (f, dt) = (fstype.map(cstr), data.map(cstr));
    libc::mount(s.as_ptr(), d.as_ptr(), f.as_ref().map_or(std::ptr::null(), |x| x.as_ptr()), flags, dt.as_ref().map_or(std::ptr::null(), |x| x.as_ptr() as *const _)) == 0
}
unsafe fn mkdir_p(path: &str) -> bool {
    let mut cur = String::new();
    for comp in path.split('/').filter(|c| !c.is_empty()) {
        cur.push('/');
        cur.push_str(comp);
        let c = cstr(&cur);
        if libc::mkdir(c.as_ptr(), 0o755) != 0 && *libc::__errno_location() != libc::EEXIST { return false; }
    }
    true
}
unsafe fn touch(path: &str) -> bool {
    let c = cstr(path);
    let fd = libc::open(c.as_ptr(), libc::O_CREAT | libc::O_WRONLY | libc::O_CLOEXEC, 0o644);
    if fd < 0 { return false; }
    libc::close(fd);
    true
}
/// Read-only remount of an existing bind mount. In a user namespace the kernel refuses (EPERM) a remount that drops the
/// "locked" flags inherited from the source mount, so nosuid/nodev/noexec/noatime/nodiratime/relatime are read back from
/// `statvfs` and carried over.
unsafe fn ro_remount(path: &str) -> bool {
    let c = cstr(path);
    let mut st: libc::statvfs = std::mem::zeroed();
    if libc::statvfs(c.as_ptr(), &mut st) != 0 { return false; }
    let keep = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC | libc::MS_NOATIME | libc::MS_NODIRATIME | libc::MS_RELATIME;
    let flags = (st.f_flag as libc::c_ulong) & keep;
    mnt("none", path, None, libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY | flags, None)
}
unsafe fn bind(src: &str, dst: &str, ro: bool) -> bool {
    mnt(src, dst, None, libc::MS_BIND | libc::MS_REC, None) && (!ro || ro_remount(dst))
}

/// "stage: strerror", with errno read FIRST (formatting allocates and could clobber it).
unsafe fn errs(stage: &str) -> String {
    let e = *libc::__errno_location();
    format!("{}: {}", stage, io::Error::from_raw_os_error(e))
}

/// The namespace entry sequence of a real step, shared by `run_step` and the capability probe so they cannot drift:
/// unshare, setgroups/uid_map/gid_map, private mounts. (The pid-namespace fork follows in the caller.)
unsafe fn enter_namespaces(uid: libc::uid_t, gid: libc::gid_t, allow_net: bool) -> Result<(), String> {
    let mut flags = libc::CLONE_NEWUSER | libc::CLONE_NEWNS | libc::CLONE_NEWPID | libc::CLONE_NEWIPC | libc::CLONE_NEWUTS;
    if !allow_net { flags |= libc::CLONE_NEWNET; }
    if libc::unshare(flags) != 0 { return Err(errs("unshare")); }
    write_path("/proc/self/setgroups", "deny");
    if !write_path("/proc/self/uid_map", &format!("{} {} 1\n", uid, uid)) { return Err(errs("write uid_map")); }
    if !write_path("/proc/self/gid_map", &format!("{} {} 1\n", gid, gid)) { return Err(errs("write gid_map")); }
    if libc::mount(std::ptr::null(), b"/\0".as_ptr() as *const _, std::ptr::null(), libc::MS_REC | libc::MS_PRIVATE, std::ptr::null()) != 0 { return Err(errs("make mounts private")); }
    Ok(())
}

/// Run the REAL sequence (namespaces, id maps, private mounts, pid-namespace fork, minimal root with bind mounts, /dev nodes,
/// tmpfs, `pivot_root`) in a throwaway child and report whether it worked. This is what decides `Mode::Full` versus the
/// Landlock-only fallback: a bare `unshare(CLONE_NEWUSER)` succeeding proves nothing (AppArmor's
/// `kernel.apparmor_restrict_unprivileged_userns` lets it succeed and then refuses the mounts). The child lives in its own mount
/// namespace, so nothing it does is visible on the host. `Err` carries the failing stage and errno.
pub(crate) fn probe_namespace_sequence() -> Result<(), String> {
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    let mut ep = [0i32; 2];
    unsafe {
        if libc::pipe2(ep.as_mut_ptr(), libc::O_CLOEXEC) != 0 { return Err(errs("pipe")); }
        let pid = libc::fork();
        if pid < 0 { return Err(errs("fork")); }
        if pid == 0 {
            let die = |m: &str| -> ! { libc::write(ep[1], m.as_ptr() as *const _, m.len()); libc::_exit(1) };
            if let Err(e) = enter_namespaces(uid, gid, false) { die(&e); }
            let c = libc::fork();
            if c < 0 { die(&errs("fork into pid namespace")); }
            if c > 0 {
                libc::close(ep[1]);
                let mut st = 0;
                libc::waitpid(c, &mut st, 0);
                libc::_exit(if libc::WIFEXITED(st) { libc::WEXITSTATUS(st) } else { 1 });
            }
            match setup_rootfs(&[], true) { Ok(_) => libc::_exit(0), Err(e) => die(&e) }
        }
        libc::close(ep[1]);
        let mut msg = String::new();
        { let mut f = std::fs::File::from_raw_fd(ep[0]); let _ = f.read_to_string(&mut msg); }
        let mut st = 0;
        libc::waitpid(pid, &mut st, 0);
        if libc::WIFEXITED(st) && libc::WEXITSTATUS(st) == 0 && msg.is_empty() { Ok(()) } else { Err(if msg.is_empty() { "the throwaway child died".to_string() } else { msg }) }
    }
}

const SYS_DIRS: &[&str] = &["usr", "bin", "sbin", "lib", "lib32", "lib64", "libx32"];
const ETC_FILES: &[&str] = &["ld.so.cache", "ld.so.conf"];
const DEV_NODES: &[&str] = &["null", "zero", "urandom", "random"];

/// Build a minimal root under a private tmpfs and `pivot_root` into it (P0-23). Returns notes for best-effort pieces; `Err` aborts
/// the step. Runs in the child, inside the new pid and mount namespaces.
unsafe fn setup_rootfs(roots: &[(String, bool)], ro_bind: bool) -> Result<Vec<String>, String> {
    let mut notes = vec![];
    for (p, _) in roots {
        if p == "/tmp" || p.starts_with("/tmp/") { return Err(format!("root {} lies under /tmp, which the staging tmpfs hides; use another location", p)); }
    }
    if !mnt("tmpfs", "/tmp", Some("tmpfs"), libc::MS_NOSUID | libc::MS_NODEV, Some("size=32m,mode=0755")) { return Err(errs("mount staging tmpfs on /tmp")); }
    let nr = "/tmp/root";
    if !mkdir_p(nr) || !mnt(nr, nr, None, libc::MS_BIND | libc::MS_REC, None) { return Err(errs("create the new root")); }
    for n in SYS_DIRS {
        let src = format!("/{}", n);
        let c = cstr(&src);
        let mut st: libc::stat = std::mem::zeroed();
        if libc::lstat(c.as_ptr(), &mut st) != 0 { continue; }
        let dst = format!("{}/{}", nr, n);
        if (st.st_mode & libc::S_IFMT) == libc::S_IFLNK {
            let mut buf = [0u8; 256];
            let l = libc::readlink(c.as_ptr(), buf.as_mut_ptr() as *mut _, buf.len() - 1);
            if l <= 0 { return Err(errs(&format!("readlink {}", src))); }
            let tgt = String::from_utf8_lossy(&buf[..l as usize]).into_owned();
            if libc::symlink(cstr(&tgt).as_ptr(), cstr(&dst).as_ptr()) != 0 { return Err(errs(&format!("symlink {}", dst))); }
        } else {
            if !mkdir_p(&dst) || !bind(&src, &dst, ro_bind) { return Err(errs(&format!("bind {} (read-only: {})", src, ro_bind))); }
        }
    }
    if !mkdir_p(&format!("{}/etc", nr)) { return Err(errs("mkdir etc")); }
    for f in ETC_FILES {
        let src = format!("/etc/{}", f);
        if std::path::Path::new(&src).exists() {
            let dst = format!("{}/etc/{}", nr, f);
            if !touch(&dst) || !bind(&src, &dst, ro_bind) { return Err(errs(&format!("bind {}", src))); }
        }
    }
    if std::path::Path::new("/etc/ld.so.conf.d").is_dir() {
        let dst = format!("{}/etc/ld.so.conf.d", nr);
        if !mkdir_p(&dst) || !bind("/etc/ld.so.conf.d", &dst, ro_bind) { return Err(errs("bind /etc/ld.so.conf.d")); }
    }
    if !mkdir_p(&format!("{}/dev", nr)) { return Err(errs("mkdir dev")); }
    for n in DEV_NODES {
        let dst = format!("{}/dev/{}", nr, n);
        if !touch(&dst) || !mnt(&format!("/dev/{}", n), &dst, None, libc::MS_BIND, None) { return Err(errs(&format!("bind /dev/{}", n))); }
    }
    if !mkdir_p(&format!("{}/proc", nr)) { return Err(errs("mkdir proc")); }
    if !mnt("proc", &format!("{}/proc", nr), Some("proc"), libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC, None) {
        notes.push(format!("/proc not mounted in the new root: {}", std::io::Error::last_os_error()));
    }
    if !mkdir_p(&format!("{}/tmp", nr)) || !mnt("tmpfs", &format!("{}/tmp", nr), Some("tmpfs"), libc::MS_NOSUID | libc::MS_NODEV, Some("size=16m,mode=1777")) { return Err(errs("mount private /tmp")); }
    for (p, w) in roots {
        let dst = format!("{}{}", nr, p);
        if !mkdir_p(&dst) || !bind(p, &dst, ro_bind && !*w) { return Err(errs(&format!("bind root {} (writable: {})", p, w))); }
    }
    let ncs = cstr(nr);
    if libc::chdir(ncs.as_ptr()) != 0 { return Err(errs("chdir new root")); }
    if libc::syscall(libc::SYS_pivot_root, b".\0".as_ptr(), b".\0".as_ptr()) != 0 { return Err(errs("pivot_root")); }
    if libc::umount2(b".\0".as_ptr() as *const _, libc::MNT_DETACH) != 0 { return Err(errs("detach the old root")); }
    if libc::chdir(b"/\0".as_ptr() as *const _) != 0 { return Err(errs("chdir /")); }
    Ok(notes)
}

const SYSTEM_RO: &[&str] = &["/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32", "/etc/ld.so.cache", "/etc/ld.so.conf", "/etc/ld.so.conf.d", "/dev/zero", "/dev/urandom", "/dev/random", "/proc"];

fn drain(fd: i32, cap: usize) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match f.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => { if out.len() < cap { let take = n.min(cap - out.len()); out.extend_from_slice(&buf[..take]); } } // keep draining past the cap
            }
        }
        out
    })
}

impl SandboxBackend for NamespaceBackend {
    fn name(&self) -> &'static str { "namespace" }
    fn probe(&self) -> SandboxCaps { self.caps.clone() }

    fn kill_own_cgroup(&self, dir: &str) -> io::Result<()> { Cgroup { dir: dir.into() }.kill() }

    fn run_step(&self, spec: &StepSpec) -> Result<StepOutcome, SandboxError> {
        if spec.argv.is_empty() { return Err(SandboxError::Setup("empty argv".into())); }
        let decision = decide(&self.caps, Needs { exec: true, no_net: !spec.allow_net });
        if !decision.allowed { return Err(SandboxError::Refused(decision)); }
        let mode = decision.mode;
        let use_ns = matches!(mode, Mode::Full);
        let o = self.opts;
        let pivot = use_ns && o.pivot_root;
        let ro_bind = use_ns && o.ro_bind;
        let mut layers: Vec<String> = vec![];
        let mut not_applied: Vec<&'static str> = vec![];

        // seccomp program (built before fork: no allocation needed in the child)
        let filter = if o.seccomp { seccomp::build_filter(spec.allow_net) } else { None };
        if o.seccomp && filter.is_none() { return Err(SandboxError::Setup("seccomp: this architecture has no allowlist table".into())); }

        // cgroup v2 limits when delegated; rlimits otherwise.
        let mut cg: Option<Cgroup> = None;
        if self.caps.cgroup_v2.ok() {
            if let Some(base) = cgroup::own_dir() {
                let name = format!("mpodol-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.as_nanos()).unwrap_or(0));
                if let Ok(c) = Cgroup::create(&base, &name) {
                    if c.set_limits(spec.limits.memory_bytes, spec.limits.max_pids).is_ok() { cg = Some(c); } else { c.remove(); }
                }
            }
        }
        match &cg { Some(c) => layers.push(format!("cgroup2 limits ({})", c.dir.display())), None => layers.push("rlimits (AS, NPROC, CPU; weaker than cgroups: NPROC is per-user)".into()) }

        // Landlock rules. Paths are the same inside and outside the new root, because roots are bound at their own path.
        let mut rules: Vec<FsRule> = SYSTEM_RO.iter().map(|p| FsRule { path: p.to_string(), write: false }).collect();
        rules.push(FsRule { path: "/dev/null".into(), write: true });
        for r in &spec.roots { rules.push(FsRule { path: r.path.clone(), write: r.writable || !o.landlock_ro_roots }); }
        if use_ns { rules.push(FsRule { path: "/tmp".into(), write: true }); }
        let deny_tcp = !spec.allow_net;
        let mount_roots: Vec<(String, bool)> = spec.roots.iter().map(|r| (r.path.clone(), r.writable)).collect();

        let argv: Vec<CString> = spec.argv.iter().map(|a| cstr(a)).collect();
        let mut argv_p: Vec<*const libc::c_char> = argv.iter().map(|c| c.as_ptr()).collect();
        argv_p.push(std::ptr::null());
        let cg_procs = cg.as_ref().map(|c| c.procs_file().to_string_lossy().into_owned());
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let lim = spec.limits.clone();
        let allow_net = spec.allow_net;

        let (mut outp, mut errp, mut ep) = ([0i32; 2], [0i32; 2], [0i32; 2]);
        unsafe {
            if libc::pipe2(outp.as_mut_ptr(), libc::O_CLOEXEC) != 0 || libc::pipe2(errp.as_mut_ptr(), libc::O_CLOEXEC) != 0 || libc::pipe2(ep.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
                return Err(SandboxError::Spawn(io::Error::last_os_error()));
            }
        }
        let pid = unsafe { libc::fork() };
        if pid < 0 { return Err(SandboxError::Spawn(io::Error::last_os_error())); }
        if pid == 0 {
            // ---- child ----
            unsafe {
                // Messages to the parent through the error pipe: "NOTE:" lines are informational, "FAIL:" aborts the step.
                let say = |tag: &str, msg: &str| { let m = format!("{}{}\n", tag, msg); libc::write(ep[1], m.as_ptr() as *const _, m.len()); };
                let fail = |msg: &str| -> ! { say("FAIL:", &format!("{}: {}", msg, io::Error::last_os_error())); libc::_exit(127) };
                libc::setpgid(0, 0);
                let devnull = libc::open(b"/dev/null\0".as_ptr() as *const _, libc::O_RDONLY);
                libc::dup2(devnull, 0);
                libc::dup2(outp[1], 1);
                libc::dup2(errp[1], 2);
                if let Some(p) = &cg_procs { if !write_path(p, "0") { fail("join cgroup"); } }
                let lr = |res: libc::c_int, v: u64| { let r = libc::rlimit { rlim_cur: v as libc::rlim_t, rlim_max: v as libc::rlim_t }; libc::setrlimit(res as _, &r) };
                lr(libc::RLIMIT_CORE as _, 0);
                lr(libc::RLIMIT_NOFILE as _, 256);
                lr(libc::RLIMIT_CPU as _, lim.cpu_seconds);
                if cg_procs.is_none() {
                    lr(libc::RLIMIT_AS as _, lim.memory_bytes);
                    lr(libc::RLIMIT_NPROC as _, lim.max_pids);
                }
                if use_ns {
                    if let Err(e) = enter_namespaces(uid, gid, allow_net) { say("FAIL:", &e); libc::_exit(127); }
                    // New PID namespace applies to children only: fork once; the child is pid 1 of the namespace.
                    let c = libc::fork();
                    if c < 0 { fail("fork into pid namespace"); }
                    if c > 0 {
                        libc::close(ep[1]); // the waiter must not keep the error pipe open
                        let mut st = 0;
                        libc::waitpid(c, &mut st, 0);
                        if libc::WIFSIGNALED(st) {
                            // Die of the same signal, so the caller sees "killed by SIGSYS", not an exit code that merely looks like it.
                            let sig = libc::WTERMSIG(st);
                            libc::signal(sig, libc::SIG_DFL);
                            libc::kill(libc::getpid(), sig);
                            libc::_exit(128 + sig);
                        }
                        libc::_exit(libc::WEXITSTATUS(st));
                    }
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                    if pivot {
                        match setup_rootfs(&mount_roots, o.ro_bind) { Ok(notes) => for n in notes { say("NOTE:", &n); }, Err(e) => { say("FAIL:", &format!("root filesystem: {}", e)); libc::_exit(127); } }
                    } else {
                        if !mnt("tmpfs", "/tmp", Some("tmpfs"), libc::MS_NOSUID | libc::MS_NODEV, Some("size=16m,mode=1777")) { fail("mount private tmpfs on /tmp"); }
                        if ro_bind { for (p, w) in &mount_roots { if !*w && !bind(p, p, true) { fail(&format!("read-only bind of {}", p)); } } }
                    }
                }
                if let Err(e) = landlock::restrict_self(&rules, deny_tcp) { say("FAIL:", &format!("landlock: {}", e)); libc::_exit(127); }
                if let Some(f) = &filter { if let Err(e) = seccomp::install(f) { say("FAIL:", &format!("seccomp: {}", e)); libc::_exit(127); } }
                libc::execvp(argv_p[0], argv_p.as_ptr());
                fail("execvp");
            }
        }
        // ---- parent ----
        unsafe { libc::close(outp[1]); libc::close(errp[1]); libc::close(ep[1]); }
        let (h_out, h_err) = (drain(outp[0], lim.output_cap), drain(errp[0], lim.output_cap));
        let mut setup_msgs = String::new();
        unsafe { let mut f = std::fs::File::from_raw_fd(ep[0]); let _ = f.read_to_string(&mut setup_msgs); }

        let start = Instant::now();
        let mut timed_out = false;
        let mut status = 0;
        loop {
            let r = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
            if r == pid { break; }
            if r < 0 { break; }
            if start.elapsed() > Duration::from_millis(lim.wall_ms) {
                timed_out = true;
                if let Some(c) = &cg { let _ = c.kill(); }
                unsafe { libc::kill(-pid, libc::SIGKILL); libc::waitpid(pid, &mut status, 0); }
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        // Cleanup: nothing of this step may outlive it.
        let cgroup_oom_kills = cg.as_ref().and_then(|c| c.oom_kills());
        match &cg {
            Some(c) => { let _ = c.kill(); c.remove(); }
            None => unsafe { libc::kill(-pid, libc::SIGKILL); },
        }
        let stdout = h_out.join().unwrap_or_default();
        let stderr = h_err.join().unwrap_or_default();
        let failures: Vec<&str> = setup_msgs.lines().filter_map(|l| l.strip_prefix("FAIL:")).collect();
        if !failures.is_empty() { return Err(SandboxError::Setup(failures.join("; "))); }
        let notes: Vec<String> = setup_msgs.lines().filter_map(|l| l.strip_prefix("NOTE:")).map(String::from).collect();

        if use_ns { layers.extend(["user namespace", "mount namespace", "pid namespace"].map(String::from)); if !spec.allow_net { layers.push("net namespace (no interfaces)".into()); } }
        if pivot { layers.push("pivot_root into a minimal root (host filesystem absent)".into()); } else if use_ns { not_applied.push("pivot_root (disabled by options): host / stays visible, Landlock denies what is not granted"); }
        if ro_bind { layers.push("read-only bind mounts (read-only roots and system dirs)".into()); } else if use_ns { not_applied.push("read-only bind mounts (disabled by options): Landlock only"); }
        if !use_ns { not_applied.push("namespaces, pivot_root and bind mounts (user namespaces unavailable: Landlock-only fallback)"); }
        layers.push("no_new_privs".into());
        layers.push(format!("landlock (ABI {}){}", self.caps.landlock_abi.unwrap_or(0), if deny_tcp && self.caps.landlock_abi.unwrap_or(0) >= 4 { " + TCP denied" } else { "" }));
        if filter.is_some() { layers.push("seccomp allowlist".into()); } else { not_applied.push("seccomp allowlist (disabled by options)"); }
        let (exit_code, signal) = if libc::WIFEXITED(status) { (Some(libc::WEXITSTATUS(status)), None) } else if libc::WIFSIGNALED(status) { (None, Some(libc::WTERMSIG(status))) } else { (None, None) };
        Ok(StepOutcome { exit_code, signal, stdout, stderr, timed_out, mode, layers, not_applied, notice: decision.notice, notes, cgroup_oom_kills })
    }
}
