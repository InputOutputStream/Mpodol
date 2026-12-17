//! Process confinement attack tests against `NamespaceBackend`. Tests that need a capability the machine lacks print
//! `SANDBOX-SKIP: <reason>` and return; the skip count goes into result.md.
use mpodol_core::sandbox::backend::{Limits, Root, SandboxBackend, SandboxError, StepSpec};
use mpodol_core::sandbox::caps::{probe, Cap};
use mpodol_core::sandbox::policy::{decide, Mode, Needs};
use mpodol_core::sandbox::NamespaceBackend;
use std::net::TcpListener;

fn skip(why: &str) { println!("SANDBOX-SKIP: {}", why); }
fn dir(tag: &str) -> String {
    let d = format!("/var/tmp/mpodol-sbx-{}-{}", tag, std::process::id());
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}
fn spec(argv: &[&str], roots: Vec<Root>) -> StepSpec {
    StepSpec { argv: argv.iter().map(|s| s.to_string()).collect(), roots, allow_net: false, limits: Limits { wall_ms: 8000, ..Limits::default() } }
}
fn full_backend() -> Option<NamespaceBackend> {
    let c = probe();
    if !(c.userns.ok() && c.landlock.ok()) { skip(&format!("full mode needs userns+landlock: {}", c.report().replace('\n', " | "))); return None; }
    Some(NamespaceBackend::with_caps(c))
}
/// Same machine, user namespaces pretended blocked: exercises the Landlock-only fallback for real.
fn fallback_backend() -> Option<NamespaceBackend> {
    let mut c = probe();
    if !c.landlock.ok() { skip("fallback mode needs landlock"); return None; }
    c.userns = Cap::Missing("simulated: AppArmor blocks unprivileged user namespaces".into());
    Some(NamespaceBackend::with_caps(c))
}
fn out(o: &mpodol_core::sandbox::StepOutcome) -> String { format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)) }

#[test]
fn runs_a_command_and_reports_the_layers_and_what_is_not_applied() {
    let Some(b) = full_backend() else { return };
    let o = b.run_step(&spec(&["echo", "hi"], vec![])).unwrap();
    assert_eq!(o.exit_code, Some(0), "{}", out(&o));
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "hi");
    println!("layers: {:?}\nnot applied: {:?}", o.layers, o.not_applied);
    for want in ["user namespace", "mount namespace", "pid namespace", "net namespace", "pivot_root", "read-only bind mounts", "no_new_privs", "landlock", "seccomp allowlist"] {
        assert!(o.layers.iter().any(|l| l.contains(want)), "layer {:?} missing from {:?}", want, o.layers);
    }
    assert!(o.not_applied.is_empty(), "nothing the design calls for may be silently missing: {:?}", o.not_applied);
}

#[test]
fn files_outside_the_roots_are_unreadable_and_ro_root_is_unwritable() {
    for (name, b) in [("full", full_backend()), ("landlock-fallback", fallback_backend())] {
        let Some(b) = b else { continue };
        let (ro, rw) = (dir("ro"), dir("rw"));
        std::fs::write(format!("{}/f.txt", ro), "RO-DATA").unwrap();
        let roots = vec![Root { path: ro.clone(), writable: false }, Root { path: rw.clone(), writable: true }];
        let o = b.run_step(&spec(&["cat", &format!("{}/f.txt", ro)], roots.clone())).unwrap();
        assert_eq!(String::from_utf8_lossy(&o.stdout), "RO-DATA", "[{}] {}", name, out(&o));
        // full mode: the host filesystem is ABSENT (pivot_root) -> ENOENT; landlock-only fallback: present but denied -> EACCES
        let why = if name == "full" { "No such file or directory" } else { "Permission denied" };
        let o = b.run_step(&spec(&["cat", "/etc/passwd"], roots.clone())).unwrap();
        assert_ne!(o.exit_code, Some(0), "[{}] read /etc/passwd must fail", name);
        assert!(out(&o).contains(why), "[{}] expected {:?}: {}", name, why, out(&o));
        let o = b.run_step(&spec(&["cat", "/home/claude/Mpodol/Cargo.toml"], roots.clone())).unwrap();
        assert_ne!(o.exit_code, Some(0), "[{}] source tree is outside the roots", name);
        assert!(out(&o).contains(why), "[{}] expected {:?}: {}", name, why, out(&o));
        let o = b.run_step(&spec(&["sh", "-c", &format!("echo x > {}/new", ro)], roots.clone())).unwrap();
        assert_ne!(o.exit_code, Some(0), "[{}] write into the read-only root must fail", name);
        assert!(!std::path::Path::new(&format!("{}/new", ro)).exists());
        let o = b.run_step(&spec(&["sh", "-c", &format!("echo ok > {}/new", rw)], roots)).unwrap();
        assert_eq!(o.exit_code, Some(0), "[{}] {}", name, out(&o));
        assert_eq!(std::fs::read_to_string(format!("{}/new", rw)).unwrap().trim(), "ok");
    }
}

#[test]
fn network_is_denied_when_the_step_does_not_permit_it() {
    for (name, b) in [("full (net namespace)", full_backend()), ("landlock-fallback (TCP rules)", fallback_backend())] {
        let Some(b) = b else { continue };
        if name.starts_with("landlock") && probe().landlock_abi.unwrap_or(0) < 4 { skip("landlock ABI < 4 cannot deny TCP"); continue; }
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.set_nonblocking(true).unwrap();
        let port = l.local_addr().unwrap().port();
        // socket() itself may already be refused (seccomp, full mode); in the Landlock-only fallback the connect is refused.
        let py = format!("import socket,sys\ntry:\n s=socket.socket();s.settimeout(3);s.connect(('127.0.0.1',{}));print('CONNECTED')\nexcept Exception as e:\n print('DENIED',e);sys.exit(3)", port);
        let o = b.run_step(&spec(&["python3", "-c", &py], vec![])).unwrap();
        println!("[{}] {}", name, out(&o).trim());
        assert_eq!(o.exit_code, Some(3), "[{}] {}", name, out(&o));
        assert!(l.accept().is_err(), "[{}] the listener must not have seen a connection", name);
    }
}

#[test]
fn control_network_allowed_when_permitted_in_fallback_mode() {
    // Control for the test above: with allow_net the same connect must succeed, so the denial is the sandbox's doing.
    let Some(b) = fallback_backend() else { return };
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let py = format!("import socket\ns=socket.socket();s.settimeout(3);s.connect(('127.0.0.1',{}));print('CONNECTED')", port);
    let mut s = spec(&["python3", "-c", &py], vec![]);
    s.allow_net = true;
    let o = b.run_step(&s).unwrap();
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "CONNECTED", "{}", out(&o));
}

#[test]
fn fork_bomb_is_capped() {
    let Some(b) = full_backend() else { return };
    if unsafe { libc::getuid() } == 0 && !probe().cgroup_v2.ok() { skip("fork-bomb cap: running as root without cgroup v2; RLIMIT_NPROC does not bind root. Run as a normal user or with cgroup delegation"); return; }
    let py = "import os,time\nn=0\nfor i in range(300):\n try:\n  p=os.fork()\n except OSError:\n  break\n if p==0:\n  time.sleep(20); os._exit(0)\n n+=1\nprint('started=%d' % n)";
    let mut s = spec(&["python3", "-c", py], vec![]);
    s.limits.max_pids = 24;
    let o = b.run_step(&s).unwrap();
    let t = String::from_utf8_lossy(&o.stdout).to_string();
    let n: u32 = t.trim().rsplit('=').next().unwrap().parse().unwrap_or_else(|_| panic!("stdout={:?} stderr={:?}", t, String::from_utf8_lossy(&o.stderr)));
    println!("fork bomb: asked 300, got {} (cap 24); timed_out={}", n, o.timed_out);
    assert!(n > 0 && n <= 24, "started {}", n);
    assert!(!o.timed_out);
}

#[test]
fn memory_hog_is_capped() {
    let Some(b) = full_backend() else { return };
    if probe().cgroup_v2.ok() { println!("(cgroup memory.max path)"); }
    let mut s = spec(&["python3", "-c", "x = bytearray(600*1024*1024); print('ALLOCATED')"], vec![]);
    s.limits.memory_bytes = 256 << 20;
    let o = b.run_step(&s).unwrap();
    println!("memory hog: exit={:?} signal={:?} {}", o.exit_code, o.signal, out(&o).trim().lines().last().unwrap_or(""));
    assert!(!String::from_utf8_lossy(&o.stdout).contains("ALLOCATED"));
    assert!(o.exit_code != Some(0));
}

#[test]
fn timeout_kills_everything_the_step_started() {
    for (name, b) in [("full", full_backend()), ("landlock-fallback", fallback_backend())] {
        let Some(b) = b else { continue };
        let marker = format!("31{}", 337 + std::process::id() % 1000); // unique sleep argument
        let mut s = spec(&["sh", "-c", &format!("sleep {} & sleep {}", marker, marker)], vec![]);
        s.limits.wall_ms = 400;
        let o = b.run_step(&s).unwrap();
        assert!(o.timed_out, "[{}]", name);
        std::thread::sleep(std::time::Duration::from_millis(300));
        let alive = std::fs::read_dir("/proc").unwrap().filter_map(|e| e.ok()).any(|e| {
            std::fs::read(e.path().join("cmdline")).map(|c| String::from_utf8_lossy(&c).contains(&format!("sleep\0{}", marker))).unwrap_or(false)
        });
        assert!(!alive, "[{}] a process of the step survived the timeout", name);
    }
}

#[test]
fn missing_isolation_refuses_and_runs_nothing() {
    let mut c = probe();
    c.userns = Cap::Missing("simulated".into());
    c.landlock = Cap::Missing("simulated: kernel < 5.13".into());
    let b = NamespaceBackend::with_caps(c);
    let marker = format!("/var/tmp/mpodol-must-not-exist-{}", std::process::id());
    let _ = std::fs::remove_file(&marker);
    match b.run_step(&spec(&["touch", &marker], vec![])) {
        Err(SandboxError::Refused(d)) => {
            let msg = d.notice.clone().unwrap();
            println!("refusal: {}", msg);
            assert!(msg.contains("user namespaces") && msg.contains("Landlock"), "must name what is missing: {}", msg);
            assert!(!d.allowed);
        }
        other => panic!("expected a refusal, got {:?}", other.map(|o| o.exit_code)),
    }
    assert!(!std::path::Path::new(&marker).exists(), "the command ran unsandboxed");
}

#[test]
fn policy_modes_are_named_and_fail_closed() {
    let mut c = probe();
    c.openat2 = Cap::Missing("simulated: kernel < 5.6".into());
    let d = decide(&c, Needs { exec: false, no_net: false });
    assert!(!d.allowed && d.mode == Mode::Refuse && d.notice.unwrap().contains("openat2"));

    let mut c = probe();
    c.openat2 = Cap::Available("x".into());
    c.userns = Cap::Missing("simulated".into());
    c.landlock = Cap::Missing("simulated".into());
    let d = decide(&c, Needs { exec: false, no_net: false });
    assert!(d.allowed && d.mode == Mode::NoExec && d.notice.is_some(), "named read/write-via-openat2 degraded mode, with a notice");
    let d = decide(&c, Needs { exec: true, no_net: false });
    assert!(!d.allowed);

    let mut c = probe();
    c.userns = Cap::Missing("simulated".into());
    c.landlock = Cap::Available("ABI 3".into());
    c.landlock_abi = Some(3);
    let d = decide(&c, Needs { exec: true, no_net: true });
    assert!(!d.allowed, "no_net with Landlock ABI 3 and no net namespace cannot be honoured");
    let d = decide(&c, Needs { exec: true, no_net: false });
    assert!(d.allowed && d.mode == Mode::LandlockFallback);
}

/// Landlock's TCP rule and the net namespace both deny the connect, so the test above cannot tell them apart. This one
/// proves the net namespace by itself: the child lists its network interfaces (netlink, no file access needed).
#[test]
fn net_namespace_alone_hides_the_host_interfaces() {
    let py = "import socket;print(sorted(n for _,n in socket.if_nameindex()))";
    let (Some(full), Some(fb)) = (full_backend(), fallback_backend()) else { return };
    let inside = String::from_utf8_lossy(&full.run_step(&spec(&["python3", "-c", py], vec![])).unwrap().stdout).trim().to_string();
    let host = String::from_utf8_lossy(&fb.run_step(&spec(&["python3", "-c", py], vec![])).unwrap().stdout).trim().to_string();
    println!("interfaces: full(net ns) = {} ; landlock-only = {}", inside, host);
    assert_eq!(inside, "['lo']", "the net namespace must contain only a (down) loopback");
    assert_ne!(host, "['lo']", "control: without the namespace the child sees the host's interfaces (if the host has any besides lo)");
}

#[test]
fn degraded_decisions_become_events() {
    let mut c = probe();
    c.userns = Cap::Missing("simulated".into());
    c.landlock = Cap::Missing("simulated".into());
    let d = decide(&c, Needs { exec: true, no_net: false });
    let ev = d.to_event("step-1").expect("a refusal must produce an event");
    let j = serde_json::to_string(&ev).unwrap();
    println!("{}", j);
    assert!(j.contains("\"kind\":\"isolation_notice\"") && j.contains("REFUSED"));
    let full = decide(&probe(), Needs { exec: false, no_net: false });
    if full.mode == Mode::Full { assert!(full.to_event("s").is_none(), "full isolation is not noise"); }
}
