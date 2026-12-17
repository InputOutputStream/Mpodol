//! Unit-level behaviour of provenance rules, `llm: skip` and the repair hints. Corpus numbers: tests/provenance_corpus.rs.
use mpodol_core::action::parse_action;
use mpodol_core::event::Durability;
use mpodol_core::provenance::{validate_with_inputs, Inputs};
use mpodol_core::runbook::{ArgRule, LlmMode};
use mpodol_core::{run_step_with_inputs, Backend, CacheMode, CompletionRequest, EventLog, FailureCache, RejectCode, Runbook, StepOutcome};

fn rb() -> Runbook { serde_json::from_str(&std::fs::read_to_string("runbooks/provenance-example.json").unwrap()).unwrap() }
fn inputs() -> Inputs { [("note_text", "hello world"), ("pattern", "TODO")].iter().map(|(a, b)| (a.to_string(), b.to_string())).collect() }
fn act(s: &str) -> mpodol_core::Action { parse_action(s).unwrap() }
fn code(r: Result<(), mpodol_core::Reject>) -> RejectCode { r.unwrap_err().code }

#[test]
fn example_runbook_lints_and_round_trips() {
    let r = rb();
    r.lint().expect("example runbook must lint clean");
    assert_eq!(r.steps[0].llm, LlmMode::Skip);
    let back: Runbook = serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
    assert_eq!(r, back);
}

#[test]
fn equals_input_is_verbatim_and_the_hint_quotes_the_value() {
    let r = rb();
    let ok = act(r#"{"tool":"write_file","args":{"path":"/work/note.txt","content":"hello world"}}"#);
    validate_with_inputs(&r, 0, &ok, &inputs()).expect("exact value must pass");
    for bad in ["Hello World", "hello world.", " hello world", "hello  world", "hello world\n"] {
        let a = parse_action(&format!(r#"{{"tool":"write_file","args":{{"path":"/work/note.txt","content":{}}}}}"#, serde_json::to_string(bad).unwrap())).unwrap();
        let e = validate_with_inputs(&r, 0, &a, &inputs()).unwrap_err();
        assert_eq!(e.code, RejectCode::ProvenanceMismatch, "{:?}", bad);
        assert!(e.repair_hint.contains("\"hello world\""), "hint must quote the exact value: {}", e.repair_hint);
    }
    let wrong_path = act(r#"{"tool":"write_file","args":{"path":"/work/other.txt","content":"hello world"}}"#);
    assert_eq!(code(validate_with_inputs(&r, 0, &wrong_path, &inputs())), RejectCode::ProvenanceMismatch);
}

#[test]
fn flags_and_operand_order() {
    let r = rb();
    let good = act(r#"{"tool":"run_cmd","args":{"argv":["grep","-n","TODO","/work/app.log"]}}"#);
    validate_with_inputs(&r, 1, &good, &inputs()).unwrap();
    // cluster and order of flags do not matter
    validate_with_inputs(&r, 1, &act(r#"{"tool":"run_cmd","args":{"argv":["grep","-in","TODO","/work/app.log"]}}"#), &inputs()).unwrap();
    validate_with_inputs(&r, 1, &act(r#"{"tool":"run_cmd","args":{"argv":["grep","TODO","-n","/work/app.log"]}}"#), &inputs()).unwrap();
    let cases = [
        (r#"["grep","-n","/work/app.log","TODO"]"#, RejectCode::OperandMismatch, "swapped operands"),
        (r#"["grep","-n","-r","TODO","/work/app.log"]"#, RejectCode::FlagNotAllowed, "added flag outside the list"),
        (r#"["grep","TODO","/work/app.log"]"#, RejectCode::FlagMissing, "dropped required flag"),
        (r#"["grep","-n","TODO"]"#, RejectCode::OperandMismatch, "dropped operand"),
        (r#"["grep","-n","TODO","/work/app.log","extra"]"#, RejectCode::OperandMismatch, "extra operand"),
        (r#"["grep","-n","todo","/work/app.log"]"#, RejectCode::OperandMismatch, "operand case"),
    ];
    for (argv, want, why) in cases {
        let a = parse_action(&format!(r#"{{"tool":"run_cmd","args":{{"argv":{}}}}}"#, argv)).unwrap();
        let e = validate_with_inputs(&r, 1, &a, &inputs()).unwrap_err();
        assert_eq!(e.code, want, "{}: {}", why, e.reason);
        println!("{:<28} -> {:<18} hint: {}", why, e.code.as_str(), e.repair_hint);
    }
}

#[test]
fn a_missing_input_is_a_harness_error_not_a_pass() {
    let r = rb();
    let a = act(r#"{"tool":"write_file","args":{"path":"/work/note.txt","content":"hello world"}}"#);
    assert_eq!(code(validate_with_inputs(&r, 0, &a, &Inputs::new())), RejectCode::InputMissing);
}

#[test]
fn lint_rejects_nonsense_rules_and_undetermined_skip() {
    let mut bad = rb();
    bad.steps[1].llm = LlmMode::Skip; // flags are required=[-n] but allowed has -i,-c: not determined
    let errs = bad.lint().unwrap_err().join("\n");
    assert!(errs.contains("llm: skip but not every argument"), "{}", errs);
    let mut bad = rb();
    bad.steps[0].permits[0].rules.insert("content".into(), vec![ArgRule::AllowedFlags { allowed: vec!["-n".into()], required: vec![] }]);
    assert!(bad.lint().unwrap_err().join("\n").contains("not an argv argument"));
    let mut bad = rb();
    bad.steps[0].permits[0].rules.insert("nope".into(), vec![ArgRule::OneOf { values: vec!["x".into()] }]);
    assert!(bad.lint().unwrap_err().join("\n").contains("unknown argument"));
    let mut bad = rb();
    bad.steps[1].permits[0].rules.insert("argv".into(), vec![ArgRule::AllowedFlags { allowed: vec!["-n".into()], required: vec!["-i".into()] }]);
    assert!(bad.lint().unwrap_err().join("\n").contains("subset"));
}

struct NeverCalled;
impl Backend for NeverCalled {
    fn complete(&mut self, _: &CompletionRequest) -> String { panic!("the model was called on an `llm: skip` step") }
    fn label(&self) -> String { "never-called".into() }
    fn is_real_model(&self) -> bool { false }
}

#[test]
fn llm_skip_step_accepts_without_a_single_model_call() {
    let r = rb();
    let path = std::env::temp_dir().join(format!("mpodol-skip-{}.log", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let (mut log, _) = EventLog::open(&path, Durability::Relaxed).unwrap();
    let mut cache = FailureCache::new(CacheMode::Off);
    let rep = run_step_with_inputs(&r, 0, &mut NeverCalled, &mut log, &mut cache, &inputs());
    assert_eq!(rep.emissions, 0);
    match rep.outcome {
        StepOutcome::Accepted(a) => assert_eq!(a.args["content"].as_str(), Some("hello world")),
        o => panic!("{:?}", o),
    }
    // a missing input surfaces instead of guessing, still without calling the model
    let (mut log2, _) = EventLog::open(std::env::temp_dir().join(format!("mpodol-skip2-{}.log", std::process::id())), Durability::Relaxed).unwrap();
    let rep = run_step_with_inputs(&r, 0, &mut NeverCalled, &mut log2, &mut cache, &Inputs::new());
    assert!(!rep.completed() && rep.emissions == 0);
}

/// A `call` step with provenance rules: the hint of a provenance rejection reaches the model and the next emission passes.
struct Scripted(Vec<&'static str>, Vec<Option<String>>);
impl Backend for Scripted {
    fn complete(&mut self, req: &CompletionRequest) -> String { self.1.push(req.repair_hint.clone()); self.0.remove(0).to_string() }
    fn label(&self) -> String { "scripted".into() }
    fn is_real_model(&self) -> bool { false }
}
#[test]
fn provenance_hint_drives_the_repair_loop() {
    let r = rb();
    let path = std::env::temp_dir().join(format!("mpodol-rep-{}.log", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let (mut log, _) = EventLog::open(&path, Durability::Relaxed).unwrap();
    let mut cache = FailureCache::new(CacheMode::Off);
    let mut b = Scripted(vec![
        r#"{"tool":"run_cmd","args":{"argv":["grep","-n","/work/app.log","TODO"]}}"#,
        r#"{"tool":"run_cmd","args":{"argv":["grep","-n","TODO","/work/app.log"]}}"#,
    ], vec![]);
    let rep = run_step_with_inputs(&r, 1, &mut b, &mut log, &mut cache, &inputs());
    assert!(rep.completed() && rep.emissions == 2 && rep.errors == 1, "{:?}", rep);
    let hint = b.1[1].clone().expect("second request must carry the hint");
    println!("hint sent to the model: {}", hint);
    assert!(hint.contains("\"TODO\"") && hint.contains("\"/work/app.log\""));
}
