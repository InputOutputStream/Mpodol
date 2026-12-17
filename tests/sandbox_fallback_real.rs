//! The probe must run the REAL namespace sequence, and the policy must fall back to "Landlock only" when it fails.
//! Reproduces (without an AppArmor machine) what `kernel.apparmor_restrict_unprivileged_userns=1` does: unshare(CLONE_NEWUSER)
//! succeeds, the mounts inside the namespace are refused. `examples/sandbox_probe_denied --deny-mount` makes mount(2) fail with
//! EPERM in its own process, so nothing here touches this process or the host.
use std::process::Command;

fn example() -> Option<std::path::PathBuf> {
    let p = std::env::current_exe().ok()?.parent()?.parent()?.join("examples/sandbox_probe_denied");
    if p.is_file() { Some(p) } else { println!("SANDBOX-SKIP: example binary not built at {}", p.display()); None }
}
fn run(args: &[&str]) -> String {
    let o = Command::new(example().unwrap()).args(args).output().unwrap();
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

#[test]
fn control_without_the_failure_the_probe_says_full() {
    if example().is_none() { return; }
    let t = run(&["--run", "echo", "hi"]);
    if t.contains("userns       MISSING") { println!("SANDBOX-SKIP: namespaces do not work on this machine at all, control not applicable:\n{}", t); return; }
    assert!(t.contains("userns       available") && t.contains("the real sequence works"), "{}", t);
    assert!(t.contains("-> full allowed=true"), "{}", t);
    assert!(t.contains("STDOUT:hi") && t.contains("pivot_root"), "{}", t);
}

#[test]
fn mounts_refused_means_landlock_only_not_a_setup_failure() {
    if example().is_none() { return; }
    let t = run(&["--deny-mount", "--run", "echo", "hi"]);
    println!("{}", t);
    assert!(t.contains("DIAGNOSTIC: mount(2) now fails"), "{}", t);
    // the probe names the stage that failed
    assert!(t.contains("userns       MISSING") && t.contains("namespace setup fails at: make mounts private: Operation not permitted"), "{}", t);
    // the policy falls back (both network cases: Landlock ABI >= 4 can deny TCP; if the machine's ABI is lower this would refuse)
    assert!(t.contains("-> landlock-fallback allowed=true"), "policy must switch to Landlock-only: {}", t);
    // and the step really runs that way
    assert!(t.contains("RUN exit=Some(0)") && t.contains("STDOUT:hi"), "the command must run in the fallback instead of dying in setup: {}", t);
    assert!(!t.contains("RUN FAILED"), "{}", t);
    let layers = t.lines().find(|l| l.starts_with("LAYERS:")).unwrap();
    assert!(layers.contains("landlock") && layers.contains("seccomp") && !layers.contains("pivot_root") && !layers.contains("user namespace"), "{}", layers);
    assert!(t.lines().any(|l| l.starts_with("NOT_APPLIED:") && l.contains("namespaces")), "what is missing must be reported: {}", t);
}

#[test]
fn the_landlock_only_fallback_still_keeps_the_host_out() {
    if example().is_none() { return; }
    let t = run(&["--deny-mount", "--run", "cat", "/etc/passwd"]);
    assert!(t.contains("userns       MISSING") && t.contains("RUN exit=Some(1)") && t.contains("Permission denied"), "{}", t);
}
