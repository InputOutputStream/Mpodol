//! Prints the SandboxCaps probe and what the fail-closed policy would decide. Used by scripts/check-sandbox.sh.
use mpodol_core::sandbox::{decide, probe, Needs};
fn main() {
    let c = probe();
    print!("{}", c.report());
    println!("  uid          {}{}", unsafe { libc::getuid() }, if unsafe { libc::getuid() } == 0 { "  (ROOT: rlimit-based pid cap is not enforced for root; run as a normal user for the fork-bomb case)" } else { "" });
    for (label, n) in [("read/write via openat2", Needs { exec: false, no_net: false }), ("run_cmd, network denied", Needs { exec: true, no_net: true }), ("run_cmd, network allowed", Needs { exec: true, no_net: false })] {
        let d = decide(&c, n);
        println!("policy[{:<26}] -> {:<18} allowed={} {}", label, d.mode.as_str(), d.allowed, d.notice.unwrap_or_default());
    }
}
