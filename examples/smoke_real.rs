//! Rust side of scripts/smoke-real.sh. Runs ONE bench task through LlamaCppBackend and writes what it sent and got.
//!   smoke_real --bin LLAMA_COMPLETION --model GGUF --task-json FILE --out DIR [--threads N] [--timeout S]
//!              [--prompt-file F] [--grammar-file F]      (the two overrides feed the PYTHON prompt/grammar to the Rust backend)
//!   smoke_real --resolve-only --name NAME [--lock models.lock.json]   (print the GGUF path chosen from the lock, hash verified)
//! Writes DIR/{prompt.txt, grammar.gbnf, argv.json, output.txt, run.json}. It claims nothing about a model's quality.
use mpodol_core::action::parse_action;
use mpodol_core::grammar::compile_step;
use mpodol_core::llamacpp::{LlamaCppBackend, LlamaCppConfig};
use mpodol_core::models::{resolve, resolve_file, ModelLock, ModelSearch, Verify};
use mpodol_core::runbook::Runbook;
use mpodol_core::{validate, Backend, CompletionRequest};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn arg(args: &[String], name: &str) -> Option<String> { args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned() }
fn die(m: &str) -> ! { eprintln!("smoke_real: {}", m); std::process::exit(2) }

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.iter().any(|x| x == "--resolve-only") {
        let name = arg(&a, "--name").unwrap_or_else(|| die("--resolve-only needs --name"));
        let lock = ModelLock::load(Path::new(&arg(&a, "--lock").unwrap_or_else(|| "models.lock.json".into()))).unwrap_or_else(|e| die(&e.to_string()));
        match resolve(&lock, &name, &ModelSearch::from_env(), Verify::Full) { Ok(m) => println!("{}", m.path.display()), Err(e) => die(&e.to_string()) }
        return;
    }
    let bin = PathBuf::from(arg(&a, "--bin").unwrap_or_else(|| die("--bin needed")));
    let model_path = PathBuf::from(arg(&a, "--model").unwrap_or_else(|| die("--model needed")));
    let out = PathBuf::from(arg(&a, "--out").unwrap_or_else(|| die("--out needed")));
    let task: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(arg(&a, "--task-json").unwrap_or_else(|| die("--task-json needed"))).unwrap()).unwrap();
    let instruction = task["instruction"].as_str().unwrap_or_else(|| die("task has no instruction")).to_string();
    std::fs::create_dir_all(&out).unwrap();

    let model = resolve_file(&model_path, &model_path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()).unwrap_or_else(|e| die(&e.to_string()));
    for w in &model.warnings { eprintln!("WARNING: {}", w); }

    // The step: the bench-contract runbook step that permits all five tools, with the task text as its intent.
    let rb: Runbook = serde_json::from_str(&std::fs::read_to_string("runbooks/bench-actions.json").unwrap()).unwrap();
    let mut step = rb.steps[0].clone();
    step.intent = instruction;
    let grammar = compile_step(&step).unwrap_or_else(|e| die(&format!("grammar: {:?}", e)));
    let req = CompletionRequest::new(&step, &grammar, 0);

    let mut cfg = LlamaCppConfig::new(bin, model.clone());
    cfg.threads = arg(&a, "--threads").and_then(|t| t.parse().ok()).unwrap_or(4);
    cfg.timeout = Duration::from_secs(arg(&a, "--timeout").and_then(|t| t.parse().ok()).unwrap_or(600));
    cfg.mock = std::env::var("SMOKE_MOCK").map(|v| v == "1").unwrap_or(false);
    cfg.prompt_override = arg(&a, "--prompt-file").map(|f| std::fs::read_to_string(f).unwrap());
    cfg.grammar_override = arg(&a, "--grammar-file").map(|f| std::fs::read_to_string(f).unwrap());
    let mut backend = LlamaCppBackend::new(cfg).unwrap_or_else(|e| die(&e.to_string()));

    let prompt = backend.prompt_for(&req);
    let gtext = backend.grammar_for(&req).to_string();
    std::fs::write(out.join("prompt.txt"), &prompt).unwrap();
    std::fs::write(out.join("grammar.gbnf"), &gtext).unwrap();
    // argv with the two long/volatile values replaced, so it can be diffed against the Python side
    let argv: Vec<String> = backend.build_args(&prompt, Path::new("<GRAMMAR_FILE>")).into_iter().map(|x| if x == prompt { "<PROMPT>".to_string() } else { x }).collect();
    std::fs::write(out.join("argv.json"), serde_json::to_string_pretty(&argv).unwrap()).unwrap();

    let text = backend.complete(&req);
    std::fs::write(out.join("output.txt"), &text).unwrap();
    let info = backend.last_run().cloned().unwrap_or_default();
    let verdict = match parse_action(&text) {
        Err(e) => format!("not parsed: {}", e.reason),
        Ok(act) => match validate(&rb, 0, &act) { Ok(()) => "parsed and passes the structural validator".to_string(), Err(r) => format!("parsed, rejected by the validator: {}", r.reason) },
    };
    let run = serde_json::json!({
        "label": backend.label(), "template": model.template.name(), "template_how": model.template_how, "quant": model.quant, "sha256": model.sha256,
        "exit_code": info.exit_code, "signal": info.signal, "timed_out": info.timed_out, "wall_s": info.wall.as_secs_f64(), "gen_tps": info.gen_tps,
        "peak_rss_kb": info.peak_rss_kb, "stderr_tail": info.stderr_tail.lines().rev().take(6).collect::<Vec<_>>(), "verdict": verdict,
    });
    std::fs::write(out.join("run.json"), serde_json::to_string_pretty(&run).unwrap()).unwrap();
    println!("{}", backend.label());
}
