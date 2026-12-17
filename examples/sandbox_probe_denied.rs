//! Diagnostic: reproduce "user namespaces can be created but mounts inside them are refused" (what AppArmor's
//! kernel.apparmor_restrict_unprivileged_userns does) by making mount(2) fail with EPERM in THIS process, then show what the probe
//! and the policy say, and optionally run a command through the backend.
//!   sandbox_probe_denied [--deny-mount] [--run ARGV...]
use mpodol_core::sandbox::{decide, probe, Limits, NamespaceBackend, Needs, SandboxBackend, StepSpec};
use mpodol_core::sandbox::seccomp;

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let deny = if let Some(i) = args.iter().position(|a| a == "--deny-mount") { args.remove(i); true } else { false };
    if deny {
        let f = seccomp::deny_with_eperm(&[libc::SYS_mount]).expect("x86_64/aarch64 only");
        seccomp::install(&f).expect("install the diagnostic filter");
        println!("DIAGNOSTIC: mount(2) now fails with EPERM in this process");
    }
    let caps = probe();
    print!("{}", caps.report());
    for (label, n) in [("run_cmd, network denied", Needs { exec: true, no_net: true }), ("run_cmd, network allowed", Needs { exec: true, no_net: false })] {
        let d = decide(&caps, n);
        println!("policy[{:<24}] -> {} allowed={} {}", label, d.mode.as_str(), d.allowed, d.notice.unwrap_or_default());
    }
    if let Some(i) = args.iter().position(|a| a == "--run") {
        let argv: Vec<String> = args[i + 1..].to_vec();
        let b = NamespaceBackend::with_caps(caps);
        match b.run_step(&StepSpec { argv, roots: vec![], allow_net: true, limits: Limits::default() }) {
            Ok(o) => {
                println!("RUN exit={:?} signal={:?}", o.exit_code, o.signal);
                println!("STDOUT:{}", String::from_utf8_lossy(&o.stdout).trim());
                println!("STDERR:{}", String::from_utf8_lossy(&o.stderr).trim());
                println!("LAYERS:{}", o.layers.join(" | "));
                println!("NOT_APPLIED:{}", o.not_applied.join(" | "));
            }
            Err(e) => println!("RUN FAILED: {}", e),
        }
    }
}
