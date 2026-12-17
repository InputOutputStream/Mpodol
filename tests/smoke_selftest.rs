//! scripts/smoke-real.sh --self-test, inside `cargo test`: a MOCK binary and a synthetic GGUF, no model. It checks the plumbing of
//! the real-machine smoke script (argv/prompt/grammar/action comparison, the drift check against mpodol_eval.actions_model, and
//! that a planted difference or a double crash is NOT reported as a pass).
use std::process::Command;

#[test]
fn the_smoke_script_self_test_passes() {
    if Command::new("python3").arg("--version").output().is_err() { println!("SANDBOX-SKIP: python3 missing"); return; }
    let ex = std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().join("examples/smoke_real");
    if !ex.is_file() { println!("SANDBOX-SKIP: example not built at {}", ex.display()); return; }
    let o = Command::new("bash").arg("scripts/smoke-real.sh").arg("--self-test").env("SMOKE_RS", &ex).output().unwrap();
    let t = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    println!("{}", t);
    assert!(o.status.success(), "{}", t);
    assert!(t.contains("self-test: PASS (mock; no model was run)"));
    for must in ["drift check", "PLANTED different thread count", "PLANTED different action", "PLANTED crash on BOTH sides"] { assert!(t.contains(must), "missing: {}", must); }
}
