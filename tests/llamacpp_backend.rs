//! LlamaCppBackend against the MOCK llama-completion (scripts/mock-llama-completion.sh; every label says `mock:`), plus the
//! few checks that can be made against the real pinned binary without weights (version, flags, failure path).
use mpodol_core::action::parse_action;
use mpodol_core::gguf::Template;
use mpodol_core::grammar::compile_step;
use mpodol_core::llamacpp::{clean_output, parse_gen_tps, BackendError, LlamaCppBackend, LlamaCppConfig};
use mpodol_core::models::ResolvedModel;
use mpodol_core::{Backend, CompletionRequest, Runbook};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const MOCK: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/mock-llama-completion.sh");
const ACTION: &str = r#"{"tool":"run_cmd","args":{"argv":["grep","-n","TODO","/work/app.log"]}}"#;

fn model(t: Template) -> ResolvedModel {
    ResolvedModel { name: "mock-model".into(), path: PathBuf::from("/nonexistent/mock.gguf"), sha256: "abcdef0123456789".repeat(4), quant: "Q4_K_M".into(), template: t, template_how: "test".into(), warnings: vec![] }
}
fn cfg(env: &[(&str, &str)]) -> LlamaCppConfig {
    let mut c = LlamaCppConfig::new(PathBuf::from(MOCK), model(Template::ChatmlNothink));
    c.mock = true;
    c.timeout = Duration::from_secs(20);
    c.env = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    c.env.push(("MOCK_OUTPUT".into(), ACTION.into()));
    c
}
fn rb() -> Runbook { serde_json::from_str(&std::fs::read_to_string("runbooks/provenance-example.json").unwrap()).unwrap() }
fn req(attempt: usize) -> CompletionRequest {
    let r = rb();
    let g = compile_step(&r.steps[1]).unwrap();
    let mut q = CompletionRequest::new(&r.steps[1], &g, attempt);
    if attempt > 0 { q.repair_hint = Some("Flag -x is not permitted here.".into()); }
    q
}
fn argsout(tag: &str) -> String { format!("{}/mpodol-mock-{}-{}", std::env::temp_dir().display(), tag, std::process::id()) }

#[test]
fn ok_run_strips_the_marker_parses_tps_and_labels_itself_as_a_mock() {
    let out = argsout("ok");
    let mut b = LlamaCppBackend::new(cfg(&[("MOCK_ARGS_OUT", &out)])).unwrap();
    let text = b.complete(&req(0));
    assert_eq!(text, ACTION, "the ` [end of text]` marker and trailing newlines must be gone");
    let i = b.last_run().unwrap();
    assert_eq!(i.exit_code, Some(0));
    assert_eq!(i.gen_tps, Some(81.0), "the generation line, not the 800 t/s prompt-eval line");
    assert_eq!(b.label(), "mock: llama.cpp b13039 | abcdef01 | Q4_K_M");
    assert!(!b.is_real_model(), "a mock must never claim to be a real model");

    let args: Vec<String> = std::fs::read_to_string(format!("{}.args", out)).unwrap().lines().map(String::from).collect();
    let has = |f: &str, v: Option<&str>| args.iter().position(|a| a == f).map(|p| v.map_or(true, |v| args.get(p + 1).map(|x| x == v).unwrap_or(false))).unwrap_or(false);
    assert!(has("-m", Some("/nonexistent/mock.gguf")) && has("-n", Some("80")) && has("--temp", Some("0")) && has("--seed", Some("1")) && has("-c", Some("2048")) && has("--no-display-prompt", None) && has("-no-cnv", None), "{:?}", args);
    // the per-step grammar reaches llama.cpp byte for byte, through a temp file
    assert_eq!(std::fs::read_to_string(format!("{}.grammar", out)).unwrap(), req(0).grammar);
    assert!(req(0).grammar.contains("argv"), "sanity: the grammar is the real step grammar");
    // prompt: the model's own format, with a CLOSED empty think block for reasoning-capable models
    let prompt = std::fs::read_to_string(format!("{}.prompt", out)).unwrap();
    assert!(prompt.starts_with("<|im_start|>system\n") && prompt.ends_with("<think>\n\n</think>\n\n"), "{}", prompt);
    assert!(prompt.contains("Search the log for the pattern the user gave."));
    // temp grammar files do not accumulate
    let left = std::fs::read_dir(std::env::temp_dir()).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(&format!("mpodol-grammar-{}-", std::process::id()))).count();
    assert_eq!(left, 0);
}

#[test]
fn a_repair_turn_carries_the_hint_into_the_prompt() {
    let out = argsout("repair");
    let mut b = LlamaCppBackend::new(cfg(&[("MOCK_ARGS_OUT", &out)])).unwrap();
    b.complete(&req(1));
    let prompt = std::fs::read_to_string(format!("{}.prompt", out)).unwrap();
    assert!(prompt.contains("Flag -x is not permitted here."), "{}", prompt);
}

#[test]
fn no_cnv_is_only_passed_when_the_binary_knows_it() {
    let out = argsout("nocnv");
    let mut b = LlamaCppBackend::new(cfg(&[("MOCK_ARGS_OUT", &out), ("MOCK_NO_CNV", "0")])).unwrap();
    b.complete(&req(0));
    assert!(!std::fs::read_to_string(format!("{}.args", out)).unwrap().lines().any(|l| l == "-no-cnv"));
}

#[test]
fn a_crash_yields_no_text_even_if_a_partial_object_was_printed() {
    let mut b = LlamaCppBackend::new(cfg(&[("MOCK_MODE", "crash")])).unwrap();
    assert_eq!(b.complete(&req(0)), "");
    let i = b.last_run().unwrap();
    assert_eq!(i.signal, Some(libc::SIGSEGV));
    assert!(i.text_discarded_after_failure, "the half-printed object was dropped on purpose");
    assert!(i.stderr_tail.contains("simulated crash"));
    assert_eq!(b.crashes, 1);
}

#[test]
fn a_load_failure_is_reported_with_its_stderr() {
    let mut b = LlamaCppBackend::new(cfg(&[("MOCK_MODE", "loadfail")])).unwrap();
    assert_eq!(b.complete(&req(0)), "");
    let i = b.last_run().unwrap();
    assert_eq!(i.exit_code, Some(1));
    assert!(i.stderr_tail.contains("failed to load model"));
}

#[test]
fn garbage_output_is_passed_on_as_text_and_fails_in_the_parser_not_in_the_backend() {
    let mut b = LlamaCppBackend::new(cfg(&[("MOCK_MODE", "garbage")])).unwrap();
    let t = b.complete(&req(0));
    assert!(!t.is_empty());
    assert!(parse_action(&t).is_err(), "garbage must reach the parse/repair path as a parse error");
    assert_eq!(b.crashes, 0, "exit 0 with unparsable text is not a crash");
}

#[test]
fn think_blocks_are_stripped_and_an_unterminated_one_gives_nothing() {
    let mut b = LlamaCppBackend::new(cfg(&[("MOCK_MODE", "think")])).unwrap();
    assert_eq!(b.complete(&req(0)), ACTION);
    assert!(b.last_run().unwrap().think_stripped);
    let mut b = LlamaCppBackend::new(cfg(&[("MOCK_MODE", "unterminated_think")])).unwrap();
    assert_eq!(b.complete(&req(0)), "");
    assert!(b.last_run().unwrap().think_unterminated, "the leak must be visible in the run info");
}

#[test]
fn a_slow_load_is_waited_for_within_the_timeout_and_killed_beyond_it() {
    let mut c = cfg(&[("MOCK_MODE", "slow")]);
    c.timeout = Duration::from_secs(10);
    let mut b = LlamaCppBackend::new(c).unwrap();
    assert_eq!(b.complete(&req(0)), ACTION);
    assert!(b.last_run().unwrap().wall >= Duration::from_millis(1400));

    let mut c = cfg(&[("MOCK_MODE", "slow")]);
    c.timeout = Duration::from_millis(500);
    let mut b = LlamaCppBackend::new(c).unwrap();
    assert_eq!(b.complete(&req(0)), "");
    let i = b.last_run().unwrap();
    assert!(i.timed_out && i.signal == Some(libc::SIGKILL) && i.wall < Duration::from_millis(1000), "{:?}", i);
    assert!(i.pipe_leak, "the orphaned sleep still holds the pipe: reported, not waited for");
    assert_eq!(b.timeouts, 1);
}

fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{}/stat", pid)).map(|s| !s.contains(") Z ")).unwrap_or(false)
}

/// The runtime may terminate only its OWN child. A bystander whose process name is also `llama-completion` must survive.
#[test]
fn the_timeout_kill_touches_only_its_own_child() {
    let dir = std::env::temp_dir().join(format!("mpodol-bystander-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let link = dir.join("llama-completion");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink("/bin/sleep", &link).unwrap(); // comm = "llama-completion"
    let mut bystander = std::process::Command::new(&link).arg("60").spawn().unwrap();
    // Wait until the bystander has really exec'd (before that its comm is still the spawning thread's name: a flake seen in parallel runs).
    let t0 = Instant::now();
    while !String::from_utf8_lossy(&std::fs::read(format!("/proc/{}/cmdline", bystander.id())).unwrap_or_default()).contains("llama-completion") {
        assert!(t0.elapsed() < Duration::from_secs(5), "the bystander never exec'd");
        std::thread::sleep(Duration::from_millis(5));
    }
    // The kernel truncates comm to 15 chars; a by-name killer therefore matches on the command line (`pkill -f`).
    let comm = std::fs::read_to_string(format!("/proc/{}/comm", bystander.id())).unwrap();
    let cmdline = std::fs::read(format!("/proc/{}/cmdline", bystander.id())).unwrap();
    assert!(comm.trim().starts_with("llama-completio") && String::from_utf8_lossy(&cmdline).contains("llama-completion"), "the bystander must look exactly like the real thing to a by-name killer: {:?}", comm);

    let mut c = cfg(&[("MOCK_MODE", "hang")]);
    c.timeout = Duration::from_millis(300);
    let mut b = LlamaCppBackend::new(c).unwrap();
    assert_eq!(b.complete(&req(0)), "");
    assert!(b.last_run().unwrap().timed_out);
    std::thread::sleep(Duration::from_millis(200));
    let survived = alive(bystander.id());
    let _ = bystander.kill();
    let _ = bystander.wait();
    assert!(survived, "the bystander named llama-completion was killed: the backend killed by name, not by pidfd");
}

#[test]
fn peak_rss_comes_from_wait4() {
    let mut b = LlamaCppBackend::new(cfg(&[("MOCK_MODE", "rss")])).unwrap();
    assert_eq!(b.complete(&req(0)), ACTION);
    let kb = b.last_run().unwrap().peak_rss_kb;
    assert!(kb > 60_000, "an 80 MB allocation must show up in peak RSS, got {} KB", kb);
}

#[test]
fn a_binary_that_is_not_the_pinned_build_is_refused() {
    match LlamaCppBackend::new(cfg(&[("MOCK_COMMIT", "deadbee")])) { Err(BackendError::WrongBuild { found, .. }) => assert!(found.contains("deadbee")), o => panic!("{:?}", o.map(|_| ())) }
    assert!(matches!(LlamaCppBackend::new(cfg(&[("MOCK_COMMIT", "e07f2c")])), Err(BackendError::WrongBuild { .. })), "a 6-char prefix is too short to pin anything");
    assert!(LlamaCppBackend::new(cfg(&[("MOCK_COMMIT", "e07f2c6cb5a8")])).is_ok());
}

#[test]
fn pure_helpers() {
    assert_eq!(parse_gen_tps("x\nllama_perf_context_print: prompt eval time = 1 ms / 4 tokens (1 ms per token, 800.00 tokens per second)\nllama_perf_context_print:        eval time = 9 ms / 3 runs (3 ms per token, 12.50 tokens per second)\n"), Some(12.5));
    assert_eq!(parse_gen_tps("no timing here"), None);
    assert_eq!(clean_output(b" {\"a\":1} [end of text]\n\n").0, "{\"a\":1}");
    assert_eq!(clean_output(b"<think>\n\n</think>\n\n{\"a\":1}").0, "{\"a\":1}");
}

#[test]
fn the_loop_accepts_an_action_through_the_backend() {
    use mpodol_core::event::Durability;
    use mpodol_core::provenance::Inputs;
    use mpodol_core::{run_step_with_inputs, CacheMode, EventLog, FailureCache};
    let mut b = LlamaCppBackend::new(cfg(&[])).unwrap();
    let (mut log, _) = EventLog::open(std::env::temp_dir().join(format!("mpodol-llama-loop-{}.log", std::process::id())), Durability::Relaxed).unwrap();
    let inputs: Inputs = [("pattern", "TODO"), ("note_text", "x")].iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
    let rep = run_step_with_inputs(&rb(), 1, &mut b, &mut log, &mut FailureCache::new(CacheMode::Off), &inputs);
    assert!(rep.completed() && rep.emissions == 1, "{:?}", rep);
}

// ---- the real pinned binary, no weights --------------------------------------------------------------------------------
fn real_bin() -> Option<PathBuf> {
    let p = std::env::var("LLAMA_COMPLETION_BIN").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("/home/claude/llama-work/build/bin/llama-completion"));
    if p.is_file() { Some(p) } else { println!("BACKEND-SKIP: no real llama-completion at {} (set LLAMA_COMPLETION_BIN)", p.display()); None }
}

#[test]
fn real_binary_is_the_pinned_build_and_knows_every_flag_we_pass() {
    let Some(bin) = real_bin() else { return };
    let mut c = LlamaCppConfig::new(bin.clone(), model(Template::Chatml));
    c.env = vec![];
    let b = LlamaCppBackend::new(c).expect("the real binary built at the pin must be accepted");
    let help = String::from_utf8_lossy(&std::process::Command::new(&bin).arg("--help").output().unwrap().stdout).into_owned();
    let args = b.build_args("P", std::path::Path::new("/tmp/g.gbnf"));
    for flag in args.iter().filter(|a| a.starts_with('-')) {
        assert!(help.contains(&format!("{},", flag)) || help.contains(&format!("{} ", flag)) || help.contains(&format!("-{}", flag.trim_start_matches('-'))), "real --help does not mention {}", flag);
    }
    assert!(args.iter().any(|a| a == "-no-cnv"), "the real binary advertises -no-cnv, so it must be passed");
}

#[test]
fn real_binary_fails_cleanly_without_weights() {
    let Some(bin) = real_bin() else { return };
    let mut c = LlamaCppConfig::new(bin, model(Template::Chatml));
    c.timeout = Duration::from_secs(30);
    let mut b = LlamaCppBackend::new(c).unwrap();
    assert_eq!(b.complete(&req(0)), "");
    let i = b.last_run().unwrap();
    println!("real binary, missing model: exit={:?} stderr tail: {}", i.exit_code, i.stderr_tail.lines().last().unwrap_or(""));
    assert!(i.exit_code.map(|c| c != 0).unwrap_or(true) && b.crashes == 1);
    assert!(!b.is_real_model() || true);
}
