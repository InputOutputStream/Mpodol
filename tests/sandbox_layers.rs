//! One test per sandbox layer, each with an ABLATION CONTROL: the same attack with that layer switched off must succeed (or
//! behave differently), otherwise the test proves nothing about the layer. P0-22 seccomp, P0-23 pivot_root, P0-24 read-only
//! bind mounts, P0-25 cgroups. Needs user namespaces + Landlock; prints SANDBOX-SKIP otherwise.
use mpodol_core::sandbox::backend::{Limits, Root, SandboxBackend, SandboxOptions, StepSpec};
use mpodol_core::sandbox::caps::probe;
use mpodol_core::sandbox::NamespaceBackend;

fn skip(why: &str) { println!("SANDBOX-SKIP: {}", why); }
fn dir(tag: &str) -> String { let d = format!("/var/tmp/mpodol-lay-{}-{}", tag, std::process::id()); let _ = std::fs::remove_dir_all(&d); std::fs::create_dir_all(&d).unwrap(); d }
fn spec(argv: &[&str], roots: Vec<Root>, net: bool) -> StepSpec { StepSpec { argv: argv.iter().map(|s| s.to_string()).collect(), roots, allow_net: net, limits: Limits { wall_ms: 8000, ..Limits::default() } } }
fn backend(o: SandboxOptions) -> Option<NamespaceBackend> {
    let c = probe();
    if !(c.userns.ok() && c.landlock.ok() && c.seccomp.ok()) { skip(&format!("needs userns+landlock+seccomp: {}", c.report().replace('\n', " | "))); return None; }
    Some(NamespaceBackend::with_options(c, o))
}
fn on() -> SandboxOptions { SandboxOptions::default() }
fn txt(o: &mpodol_core::sandbox::StepOutcome) -> String { format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)) }

// ------------------------------------------------------------------------------------------------ P0-22 seccomp
#[test]
fn seccomp_lets_ordinary_commands_run() {
    let Some(b) = backend(on()) else { return };
    let rw = dir("ok");
    let roots = vec![Root { path: rw.clone(), writable: true }];
    for argv in [vec!["ls", "/usr"], vec!["cat", "/etc/ld.so.conf"], vec!["grep", "-c", "include", "/etc/ld.so.conf"], vec!["wc", "-l", "/etc/ld.so.conf"], vec!["head", "-n", "1", "/etc/ld.so.conf"],
        vec!["sh", "-c", "echo hi; sleep 0.05; true"], vec!["python3", "-c", "import json,os,re,sys,socket;print(json.dumps({'ok':True}))"]] {
        let o = b.run_step(&spec(&argv, roots.clone(), false)).unwrap();
        assert_eq!(o.exit_code, Some(0), "{:?} under seccomp: signal={:?} {}", argv, o.signal, txt(&o));
    }
    let o = b.run_step(&spec(&["sh", "-c", &format!("echo data > {0}/f && cat {0}/f && mkdir {0}/d && mv {0}/f {0}/d/g && rm {0}/d/g", rw)], roots, false)).unwrap();
    assert_eq!(o.exit_code, Some(0), "file operations under seccomp: {}", txt(&o));
}

#[test]
fn seccomp_kills_ptrace_unshare_and_mount_and_refuses_inet_sockets() {
    let attacks = [
        ("ptrace", "import ctypes;l=ctypes.CDLL(None,use_errno=True);r=l.ptrace(0,0,0,0);print('SURVIVED',r)"),
        ("unshare", "import os\ntry:\n os.unshare(os.CLONE_NEWNS);print('SURVIVED ok')\nexcept OSError as e:\n print('SURVIVED',e.errno)"),
        ("mount", "import ctypes;l=ctypes.CDLL(None,use_errno=True);r=l.mount(b'none',b'/tmp',b'tmpfs',0,None);print('SURVIVED',r)"),
        ("io_uring_setup", "import ctypes;l=ctypes.CDLL(None,use_errno=True);r=l.syscall(425,8,ctypes.c_void_p(0));print('SURVIVED',r)"),
    ];
    let (Some(with), Some(without)) = (backend(on()), backend(SandboxOptions { seccomp: false, ..on() })) else { return };
    for (name, py) in attacks {
        let o = with.run_step(&spec(&["python3", "-c", py], vec![], false)).unwrap();
        assert_eq!(o.signal, Some(libc::SIGSYS), "[seccomp on] {} must kill the process with SIGSYS: exit={:?} {}", name, o.exit_code, txt(&o));
        assert!(!txt(&o).contains("SURVIVED"));
        // CONTROL: without seccomp the same call is only refused (or even succeeds) by other layers: the process is not killed
        let c = without.run_step(&spec(&["python3", "-c", py], vec![], false)).unwrap();
        assert_eq!(c.signal, None, "[seccomp off] {} must not be a SIGSYS kill: {}", name, txt(&c));
        assert!(txt(&c).contains("SURVIVED"), "[seccomp off] control did not run the attack: {}", txt(&c));
        println!("{:<15} seccomp on: signal {:?}   seccomp off: {}", name, o.signal, txt(&c).trim());
    }
    // sockets: refused at creation (EACCES) when the step has no network; control: created without seccomp; allowed with network
    let sock = "import socket\ntry:\n socket.socket();print('SOCKET_CREATED')\nexcept PermissionError as e:\n print('REFUSED',e.errno)";
    let o = with.run_step(&spec(&["python3", "-c", sock], vec![], false)).unwrap();
    assert!(txt(&o).contains("REFUSED 13"), "{}", txt(&o));
    let c = without.run_step(&spec(&["python3", "-c", sock], vec![], false)).unwrap();
    assert!(txt(&c).contains("SOCKET_CREATED"), "control: without seccomp the AF_INET socket is created: {}", txt(&c));
    let n = with.run_step(&spec(&["python3", "-c", sock], vec![], true)).unwrap();
    assert!(txt(&n).contains("SOCKET_CREATED"), "with network permitted the family is allowed: {}", txt(&n));
}

// ------------------------------------------------------------------------------------------------ P0-23 pivot_root
#[test]
fn pivot_root_makes_the_host_filesystem_absent_not_just_denied() {
    let (Some(with), Some(without)) = (backend(on()), backend(SandboxOptions { pivot_root: false, ..on() })) else { return };
    let rw = dir("pivot");
    let roots = vec![Root { path: rw.clone(), writable: true }];
    // `ls /` needs READ_DIR on "/" itself, which Landlock correctly does not grant (a rule on "/" would cover everything below it),
    // so presence is probed with `[ -e ]` (stat is not restricted).
    let probe = r#"for d in home root sys run mnt opt srv boot usr dev tmp proc etc bin; do [ -e /$d ] && echo $d; done; true"#;
    let ls_root = spec(&["sh", "-c", probe], roots.clone(), false);
    let o = with.run_step(&ls_root).unwrap();
    let entries: Vec<String> = String::from_utf8_lossy(&o.stdout).split_whitespace().map(String::from).collect();
    println!("top-level paths present inside the sandbox: {:?}", entries);
    for host_only in ["home", "root", "sys", "run", "mnt", "opt", "srv", "boot"] { assert!(!entries.contains(&host_only.to_string()), "/{} must not exist inside the sandbox: {:?}", host_only, entries); }
    for must in ["usr", "dev", "tmp", "etc", "bin"] { assert!(entries.contains(&must.to_string()), "{:?}", entries); }
    // ENOENT (absent), not EACCES (present but denied)
    let o = with.run_step(&spec(&["ls", "/home"], roots.clone(), false)).unwrap();
    assert!(txt(&o).contains("No such file or directory"), "{}", txt(&o));
    // CONTROL: without pivot_root the host directory exists and Landlock answers "Permission denied" instead
    let c = without.run_step(&spec(&["ls", "/home"], roots.clone(), false)).unwrap();
    assert!(txt(&c).contains("Permission denied"), "control: {}", txt(&c));
    let c = without.run_step(&ls_root).unwrap();
    assert!(String::from_utf8_lossy(&c.stdout).split_whitespace().any(|e| e == "home"), "control: the host /home is visible without pivot_root");
    // the roots are still usable at their own path
    let o = with.run_step(&spec(&["sh", "-c", &format!("echo ok > {0}/f && cat {0}/f", rw)], roots, false)).unwrap();
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "ok", "{}", txt(&o));
}

#[test]
fn a_root_under_tmp_is_refused_with_pivot_root_instead_of_silently_vanishing() {
    let Some(b) = backend(on()) else { return };
    let r = b.run_step(&spec(&["ls"], vec![Root { path: "/tmp/x".into(), writable: true }], false));
    assert!(r.is_err() && r.unwrap_err().to_string().contains("under /tmp"));
}

#[test]
fn the_sandbox_sees_only_its_own_processes() {
    let (Some(with), Some(without)) = (backend(on()), backend(SandboxOptions { pivot_root: false, ..on() })) else { return };
    let count = "ls /proc | grep -c '^[0-9]'";
    let o = with.run_step(&spec(&["sh", "-c", count], vec![], false)).unwrap();
    if !o.notes.is_empty() { skip(&format!("/proc could not be mounted in the new root ({:?}); process visibility not checked", o.notes)); return; }
    let n: u32 = String::from_utf8_lossy(&o.stdout).trim().parse().unwrap_or(999);
    let c = without.run_step(&spec(&["sh", "-c", count], vec![], false)).unwrap();
    let host: u32 = String::from_utf8_lossy(&c.stdout).trim().parse().unwrap_or(0);
    println!("processes visible: with pivot_root {} ; without (host /proc) {}", n, host);
    assert!(n <= 6, "only the step's own few processes may be visible, saw {}", n);
    if host <= n { skip(&format!("control inconclusive: the host shows only {} processes", host)); }
}

// ------------------------------------------------------------------------------------------------ P0-24 read-only bind mounts
#[test]
fn read_only_bind_mount_holds_even_when_landlock_would_allow_the_write() {
    // landlock_ro_roots:false grants WRITE on the read-only root to Landlock, so only the mount can stop the write.
    let (Some(with), Some(without)) = (backend(SandboxOptions { landlock_ro_roots: false, ..on() }), backend(SandboxOptions { landlock_ro_roots: false, ro_bind: false, ..on() })) else { return };
    let ro = dir("ro");
    std::fs::write(format!("{}/f.txt", ro), "ORIGINAL").unwrap();
    let roots = vec![Root { path: ro.clone(), writable: false }];
    let attack = &format!("echo PWNED > {0}/f.txt; echo PWNED > {0}/new.txt", ro);
    let o = with.run_step(&spec(&["sh", "-c", attack], roots.clone(), false)).unwrap();
    assert!(txt(&o).contains("Read-only file system"), "the mount must answer EROFS: {}", txt(&o));
    assert_eq!(std::fs::read_to_string(format!("{}/f.txt", ro)).unwrap(), "ORIGINAL");
    assert!(!std::path::Path::new(&format!("{}/new.txt", ro)).exists());
    // CONTROL: with the read-only mount off, Landlock (granted write here) lets the same command overwrite the host file
    let c = without.run_step(&spec(&["sh", "-c", attack], roots.clone(), false)).unwrap();
    assert_eq!(std::fs::read_to_string(format!("{}/f.txt", ro)).unwrap().trim(), "PWNED", "control failed: {}", txt(&c));
    // and the normal configuration (Landlock read-only AND the mount) still reads the file
    std::fs::write(format!("{}/f.txt", ro), "ORIGINAL").unwrap();
    let r = backend(on()).unwrap().run_step(&spec(&["cat", &format!("{}/f.txt", ro)], roots, false)).unwrap();
    assert_eq!(String::from_utf8_lossy(&r.stdout), "ORIGINAL");
}

#[test]
fn system_directories_are_read_only_mounts() {
    let Some(with) = backend(SandboxOptions { landlock_ro_roots: false, ..on() }) else { return };
    let o = with.run_step(&spec(&["sh", "-c", "touch /usr/mpodol-test 2>&1; echo rc=$?"], vec![], false)).unwrap();
    assert!(!txt(&o).contains("rc=0") && (txt(&o).contains("Read-only file system") || txt(&o).contains("Permission denied")), "{}", txt(&o));
}

// ------------------------------------------------------------------------------------------------ P0-25 cgroups (needs delegation)
#[test]
fn cgroup_limits_are_enforced_by_the_kernel() {
    let c = probe();
    if !c.cgroup_v2.ok() { skip(&format!("cgroup v2 not delegated: {} -- P0-25 enforcement NOT exercised on this machine", c.cgroup_v2.detail())); return; }
    let Some(b) = backend(on()) else { return };
    // Memory: the kernel must OOM-kill the hog (SIGKILL + oom_kill counter), not Python's MemoryError from an rlimit.
    let mut s = spec(&["python3", "-c", "x = bytearray(600*1024*1024); print('ALLOCATED')"], vec![], false);
    s.limits.memory_bytes = 256 << 20;
    let o = b.run_step(&s).unwrap();
    assert!(!String::from_utf8_lossy(&o.stdout).contains("ALLOCATED"));
    assert!(o.cgroup_oom_kills.unwrap_or(0) >= 1, "memory.max did not OOM-kill the hog: oom_kills={:?} exit={:?} sig={:?} {}", o.cgroup_oom_kills, o.exit_code, o.signal, txt(&o));
    assert!(!txt(&o).contains("MemoryError"), "that is the rlimit path, not the cgroup path");
    // Processes: pids.max binds even root (the rlimit does not).
    let py = "import os,time\nn=0\nfor i in range(300):\n try:\n  p=os.fork()\n except OSError:\n  break\n if p==0:\n  time.sleep(20); os._exit(0)\n n+=1\nprint('started=%d' % n)";
    let mut s = spec(&["python3", "-c", py], vec![], false);
    s.limits.max_pids = 24;
    let o = b.run_step(&s).unwrap();
    let n: u32 = String::from_utf8_lossy(&o.stdout).trim().rsplit('=').next().unwrap().parse().unwrap();
    assert!(n > 0 && n < 24, "pids.max must cap the fork bomb, started {}", n);
    // PLANTED FAILURE (to run once on a delegated machine): delete the `set_limits` call in backend.rs -> both asserts above must fail.
}
