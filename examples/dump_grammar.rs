//! Write the real per-step GBNF grammar of a runbook step to stdout (warnings go to stderr):
//!   cargo run -q --example dump_grammar -- <step_id> [--runbook PATH] > out.gbnf
//!   cargo run -q --example dump_grammar -- --list [--runbook PATH]
//! Without --runbook the built-in example runbook (service restart) is used.
use mpodol_core::grammar::compile_step;
use mpodol_core::runbook::{example_service_restart, Runbook};

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut path: Option<String> = None;
    if let Some(i) = args.iter().position(|a| a == "--runbook") {
        if i + 1 >= args.len() { eprintln!("--runbook needs a path"); std::process::exit(2); }
        path = Some(args.remove(i + 1));
        args.remove(i);
    }
    let rb: Runbook = match &path {
        Some(p) => match std::fs::read_to_string(p).map_err(|e| e.to_string()).and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string())) {
            Ok(r) => r,
            Err(e) => { eprintln!("cannot load runbook {}: {}", p, e); std::process::exit(2); }
        },
        None => example_service_restart(),
    };
    if let Err(errs) = rb.lint() { for e in errs { eprintln!("lint: {}", e); } std::process::exit(2); }
    if args.first().map(|a| a == "--list").unwrap_or(false) {
        for s in &rb.steps { println!("{}", s.id); }
        return;
    }
    let Some(id) = args.first() else { eprintln!("usage: dump_grammar <step_id> [--runbook PATH]   (or --list)"); std::process::exit(2); };
    let Some(step) = rb.steps.iter().find(|s| &s.id == id) else {
        eprintln!("no step {:?}; steps: {}", id, rb.steps.iter().map(|s| s.id.as_str()).collect::<Vec<_>>().join(", "));
        std::process::exit(1);
    };
    match compile_step(step) {
        Ok(g) => { for w in &g.warnings { eprintln!("WARNING: {}", w); } print!("{}", g.gbnf); }
        Err(e) => { eprintln!("grammar error: {:?}", e); std::process::exit(1); }
    }
}
