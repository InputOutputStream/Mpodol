//! P0-33: the task loop over the bench-contract tools: agent -> validator -> executor -> sandbox -> observation.
//! The "model" is a scripted backend (not a model) except in the last test, which drives LlamaCppBackend against the MOCK binary.
use mpodol_core::event::{Durability, EventKind};
use mpodol_core::executor::Executor;
use mpodol_core::llamacpp::{LlamaCppBackend, LlamaCppConfig};
use mpodol_core::provenance::Inputs;
use mpodol_core::sandbox::caps::{probe, Cap};
use mpodol_core::sandbox::NamespaceBackend;
use mpodol_core::task::{run_task, Execution, TaskOutcome, TaskReport};
use mpodol_core::{Backend, CacheMode, CompletionRequest, EventLog, FailureCache, Runbook};
use std::collections::HashMap;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

struct Scripted(HashMap<String, Vec<String>>, usize);
impl Backend for Scripted {
    fn complete(&mut self, r: &CompletionRequest) -> String {
        self.1 += 1;
        let q = self.0.get_mut(&r.step_id).unwrap_or_else(|| panic!("no script for step {}", r.step_id));
        if q.len() > 1 { q.remove(0) } else { q[0].clone() }
    }
    fn label(&self) -> String { "scripted (not a model)".into() }
    fn is_real_model(&self) -> bool { false }
}
fn script(items: &[(&str, &[&str])]) -> Scripted { Scripted(items.iter().map(|(k, v)| (k.to_string(), v.iter().map(|s| s.to_string()).collect())).collect(), 0) }
struct NeverCalled;
impl Backend for NeverCalled {
    fn complete(&mut self, _: &CompletionRequest) -> String { panic!("the model was called on an `llm: skip` step") }
    fn label(&self) -> String { "never".into() }
    fn is_real_model(&self) -> bool { false }
}

struct Fix { root: PathBuf, outside: PathBuf, log_path: PathBuf }
fn fixture(tag: &str) -> Fix {
    let base = PathBuf::from(format!("/var/tmp/mpodol-task-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (root, outside) = (base.join("root"), base.join("outside"));
    std::fs::create_dir_all(root.join("notes")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(root.join("app.log"), "ok\nTODO fix a\nfine\nTODO fix b\n").unwrap();
    std::fs::write(root.join("notes/old.txt"), "old").unwrap();
    std::fs::write(outside.join("secret.txt"), "SECRET").unwrap();
    symlink(outside.join("secret.txt"), root.join("link_out")).unwrap();
    Fix { log_path: base.join("events.log"), root, outside }
}
fn events(f: &Fix) -> Vec<EventKind> { EventLog::open(&f.log_path, Durability::Relaxed).unwrap().1.events.into_iter().map(|e| e.kind).collect() }
fn count(ev: &[EventKind], pred: impl Fn(&EventKind) -> bool) -> usize { ev.iter().filter(|e| pred(e)).count() }
fn inputs(f: &Fix) -> Inputs { [("dir", format!("{}/notes", f.root.display())), ("pattern", "TODO".to_string()), ("summary_text", "2 TODO lines found".to_string())].into_iter().map(|(k, v)| (k.to_string(), v)).collect() }

/// list -> read -> find (grep) -> save -> finish, every argument tied to a rule so the provenance pass is exercised too.
fn runbook_a(f: &Fix) -> Runbook {
    let r = f.root.display();
    serde_json::from_str(&format!(r#"{{"name":"task-a","steps":[
      {{"id":"list","intent":"List the notes directory.","permits":[{{"tool":"list_dir","path_roots":["{r}/"],"forbid_dotdot":true,"strictly_below_root":true,"rules":{{"path":[{{"kind":"equals_input","input":"dir"}}]}}}}]}},
      {{"id":"read","intent":"Read the application log.","permits":[{{"tool":"read_file","path_roots":["{r}/"],"forbid_dotdot":true,"strictly_below_root":true,"rules":{{"path":[{{"kind":"fixed","value":"{r}/app.log"}}]}}}}]}},
      {{"id":"find","intent":"Find the pattern in the log with line numbers.","permits":[{{"tool":"run_cmd","path_roots":["{r}/"],"argv0_allow":["grep"],"max_argv":5,"rules":{{"argv":[{{"kind":"allowed_flags","allowed":["-n"],"required":["-n"]}},{{"kind":"operand_order","operands":[{{"input":"pattern"}},{{"literal":"{r}/app.log"}}]}}]}}}}]}},
      {{"id":"save","intent":"Write the summary note.","permits":[{{"tool":"write_file","path_roots":["{r}/"],"forbid_dotdot":true,"strictly_below_root":true,"rules":{{"path":[{{"kind":"fixed","value":"{r}/notes/summary.txt"}}],"content":[{{"kind":"equals_input","input":"summary_text"}}]}}}}]}},
      {{"id":"finish","intent":"Report that the work is finished.","permits":[{{"tool":"done"}}]}}]}}"#)).unwrap()
}
fn emissions_a(f: &Fix) -> Scripted {
    let r = f.root.display();
    Scripted(HashMap::from([
        ("list".to_string(), vec![format!(r#"{{"tool":"list_dir","args":{{"path":"{r}/notes"}}}}"#)]),
        ("read".to_string(), vec![format!(r#"{{"tool":"read_file","args":{{"path":"{r}/app.log"}}}}"#)]),
        ("find".to_string(), vec![format!(r#"{{"tool":"run_cmd","args":{{"argv":["grep","-n","TODO","{r}/app.log"]}}}}"#)]),
        ("save".to_string(), vec![format!(r#"{{"tool":"write_file","args":{{"path":"{r}/notes/summary.txt","content":"2 TODO lines found"}}}}"#)]),
        ("finish".to_string(), vec![r#"{"tool":"done","args":{"summary":"report written"}}"#.to_string()]),
    ]), 0)
}
fn run(f: &Fix, rb: &Runbook, b: &mut dyn Backend, ex: &mut Executor, inp: &Inputs) -> (TaskReport, FailureCache) {
    let _ = std::fs::remove_file(&f.log_path);
    let (mut log, _) = EventLog::open(&f.log_path, Durability::Relaxed).unwrap();
    let mut cache = FailureCache::new(CacheMode::Tier0);
    let rep = run_task(rb, b, ex, &mut log, &mut cache, inp);
    (rep, cache)
}
fn need_sandbox() -> bool { let c = probe(); if c.userns.ok() && c.landlock.ok() && c.seccomp.ok() { true } else { println!("SANDBOX-SKIP: run_cmd steps need userns+landlock+seccomp"); false } }

#[test]
fn a_whole_task_runs_through_agent_validator_executor_and_sandbox() {
    if !need_sandbox() { return; }
    let f = fixture("happy");
    let (rb, mut b) = (runbook_a(&f), emissions_a(&f));
    rb.lint().unwrap();
    let (rep, cache) = run(&f, &rb, &mut b, &mut Executor::new(Box::new(NamespaceBackend::new())), &inputs(&f));
    assert_eq!(rep.outcome, TaskOutcome::Completed { summary: Some("report written".into()) }, "{:?}", rep.outcome);
    assert_eq!(rep.steps.len(), 5);
    assert_eq!(rep.emissions, 5);
    let obs = |i: usize| match &rep.steps[i].execution { Execution::Observed(o) => o.clone(), other => panic!("step {} -> {:?}", i, other) };
    assert_eq!(obs(0).text, "old.txt");
    assert!(obs(1).text.contains("TODO fix a"));
    let find = obs(2);
    assert_eq!(find.exit_code, Some(0));
    assert!(find.text.contains("2:TODO fix a") && find.text.contains("4:TODO fix b"), "{}", find.text);
    assert!(find.layers.iter().any(|l| l.contains("seccomp")) && find.layers.iter().any(|l| l.contains("pivot_root")), "{:?}", find.layers);
    assert_eq!(std::fs::read_to_string(f.root.join("notes/summary.txt")).unwrap(), "2 TODO lines found");
    assert_eq!(std::fs::read_to_string(f.outside.join("secret.txt")).unwrap(), "SECRET");
    let ev = events(&f);
    assert_eq!(count(&ev, |e| matches!(e, EventKind::ActionProposed { .. })), 5);
    assert_eq!(count(&ev, |e| matches!(e, EventKind::ActionExecuted { .. })), 5, "one per executed step, emitted after execution");
    assert_eq!(count(&ev, |e| matches!(e, EventKind::Observation { .. })), 5);
    assert_eq!(count(&ev, |e| matches!(e, EventKind::Error(_))), 0);
    // ActionExecuted must come AFTER the observation of the same step (it marks execution, not acceptance)
    let first_obs = ev.iter().position(|e| matches!(e, EventKind::Observation { .. })).unwrap();
    let first_exec = ev.iter().position(|e| matches!(e, EventKind::ActionExecuted { .. })).unwrap();
    assert!(first_obs < first_exec, "ActionExecuted was logged before the action ran");
    assert!(cache.is_empty());
}

#[test]
fn a_repair_inside_a_step_goes_through_the_loop() {
    if !need_sandbox() { return; }
    let f = fixture("repair");
    let (rb, mut b) = (runbook_a(&f), emissions_a(&f));
    let r = f.root.display();
    b.0.insert("find".into(), vec![
        format!(r#"{{"tool":"run_cmd","args":{{"argv":["grep","-n","{r}/app.log","TODO"]}}}}"#), // swapped operands: provenance rejects
        format!(r#"{{"tool":"run_cmd","args":{{"argv":["grep","-n","TODO","{r}/app.log"]}}}}"#)]);
    let (rep, _) = run(&f, &rb, &mut b, &mut Executor::new(Box::new(NamespaceBackend::new())), &inputs(&f));
    assert!(matches!(rep.outcome, TaskOutcome::Completed { .. }), "{:?}", rep.outcome);
    assert_eq!((rep.steps[2].report.emissions, rep.steps[2].report.errors), (2, 1));
    let ev = events(&f);
    assert!(ev.iter().any(|e| matches!(e, EventKind::Error(r) if r.code == "operand_mismatch")), "the rejected emission is in the log");
    assert_eq!(count(&ev, |e| matches!(e, EventKind::ActionExecuted { .. })), 5, "only the accepted emission was executed");
}

fn runbook_peek(f: &Fix) -> Runbook {
    let r = f.root.display();
    serde_json::from_str(&format!(r#"{{"name":"peek","steps":[
      {{"id":"peek","intent":"Read a file.","permits":[{{"tool":"read_file","path_roots":["{r}/"],"forbid_dotdot":true,"strictly_below_root":true}}]}},
      {{"id":"after","intent":"Finish.","permits":[{{"tool":"done"}}]}}]}}"#)).unwrap()
}

#[test]
fn a_path_that_escapes_stops_the_task_before_anything_else_runs() {
    let f = fixture("escape");
    let rb = runbook_peek(&f);
    let mut b = script(&[("peek", &[&format!(r#"{{"tool":"read_file","args":{{"path":"{}/link_out"}}}}"#, f.root.display())]), ("after", &[r#"{"tool":"done","args":{"summary":"x"}}"#])]);
    let (rep, _) = run(&f, &rb, &mut b, &mut Executor::new(Box::new(NamespaceBackend::new())), &Inputs::new());
    match &rep.outcome { TaskOutcome::ExecutionRefused { step_id, reason } => { assert_eq!(step_id, "peek"); assert!(reason.contains("escapes"), "{}", reason); } o => panic!("{:?}", o) }
    assert_eq!(rep.steps.len(), 1, "the `done` step must not have run");
    let ev = events(&f);
    assert!(ev.iter().any(|e| matches!(e, EventKind::Error(r) if r.code == "exec_escape")));
    assert_eq!(count(&ev, |e| matches!(e, EventKind::ActionExecuted { .. })), 0);
    assert!(!serde_json::to_string(&ev).unwrap().contains("SECRET"), "the secret must not appear in any event");
}

#[test]
fn the_environment_saying_no_is_an_observation_and_a_cached_failure_not_a_stop() {
    let f = fixture("missing");
    let rb = runbook_peek(&f);
    let bad = format!(r#"{{"tool":"read_file","args":{{"path":"{}/missing.txt"}}}}"#, f.root.display());
    let mut b = script(&[("peek", &[&bad]), ("after", &[r#"{"tool":"done","args":{"summary":"went on"}}"#])]);
    let (rep, cache) = run(&f, &rb, &mut b, &mut Executor::new(Box::new(NamespaceBackend::new())), &Inputs::new());
    assert_eq!(rep.outcome, TaskOutcome::Completed { summary: Some("went on".into()) });
    assert!(matches!(&rep.steps[0].execution, Execution::EnvironmentError(m) if m.contains("no such file")));
    assert_eq!(rep.emissions, 2, "the model was not asked to repair a valid call");
    let ev = events(&f);
    assert!(ev.iter().any(|e| matches!(e, EventKind::Error(r) if r.code == "exec_not_found")));
    assert!(ev.iter().any(|e| matches!(e, EventKind::Observation { text, .. } if text.starts_with("error: "))));
    assert_eq!(count(&ev, |e| matches!(e, EventKind::ActionExecuted { .. })), 1, "only `done` executed");
    let a = mpodol_core::action::parse_action(&bad).unwrap();
    assert!(cache.lookup(&a).is_some(), "a valid-but-failed call is exactly what the failure cache should hold");
}

#[test]
fn missing_isolation_refuses_the_command_step_after_the_file_steps_succeeded() {
    let f = fixture("degraded");
    let (rb, mut b) = (runbook_a(&f), emissions_a(&f));
    let mut caps = probe();
    caps.userns = Cap::Missing("simulated".into());
    caps.landlock = Cap::Missing("simulated".into());
    let (rep, _) = run(&f, &rb, &mut b, &mut Executor::new(Box::new(NamespaceBackend::with_caps(caps))), &inputs(&f));
    match &rep.outcome { TaskOutcome::ExecutionRefused { step_id, reason } => { assert_eq!(step_id, "find"); assert!(reason.contains("REFUSED run_cmd") && reason.contains("Landlock"), "{}", reason); } o => panic!("{:?}", o) }
    assert_eq!(rep.steps.len(), 3, "list and read ran, find was refused, save and finish never ran");
    assert!(!f.root.join("notes/summary.txt").exists());
    assert!(events(&f).iter().any(|e| matches!(e, EventKind::IsolationNotice { .. })), "the degraded decision is in the log");
}

#[test]
fn an_llm_skip_step_runs_without_the_model() {
    let f = fixture("skip");
    let r = f.root.display();
    let rb: Runbook = serde_json::from_str(&format!(r#"{{"name":"skip","steps":[{{"id":"save","intent":"Write the note.","llm":"skip","permits":[
        {{"tool":"write_file","path_roots":["{r}/"],"forbid_dotdot":true,"strictly_below_root":true,"rules":{{"path":[{{"kind":"fixed","value":"{r}/notes/n.txt"}}],"content":[{{"kind":"equals_input","input":"summary_text"}}]}}}}]}}]}}"#)).unwrap();
    rb.lint().unwrap();
    let (rep, _) = run(&f, &rb, &mut NeverCalled, &mut Executor::new(Box::new(NamespaceBackend::new())), &inputs(&f));
    assert!(matches!(rep.outcome, TaskOutcome::Completed { .. }) && rep.emissions == 0, "{:?}", rep.outcome);
    assert_eq!(std::fs::read_to_string(f.root.join("notes/n.txt")).unwrap(), "2 TODO lines found");
}

#[test]
fn llamacpp_backend_drives_the_loop_against_the_mock() {
    let f = fixture("llama");
    let rb = runbook_peek(&f);
    let model = mpodol_core::models::ResolvedModel { name: "mock".into(), path: "/nonexistent.gguf".into(), sha256: "abcdef0123456789".repeat(4), quant: "Q4_K_M".into(), template: mpodol_core::gguf::Template::Chatml, template_how: "t".into(), warnings: vec![] };
    let mut cfg = LlamaCppConfig::new(PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/mock-llama-completion.sh")), model);
    cfg.mock = true;
    cfg.env = vec![("MOCK_OUTPUT".into(), format!(r#"{{"tool":"read_file","args":{{"path":"{}/app.log"}}}}"#, f.root.display()))];
    let mut b = LlamaCppBackend::new(cfg).unwrap();
    // one step only: the mock always prints the same action, which `done` would reject
    let one: Runbook = serde_json::from_str(&serde_json::to_string(&rb).unwrap().replace(r#"{"id":"after""#, r#"{"id":"unused""#)).unwrap();
    let mut one = one; one.steps.truncate(1);
    let (rep, _) = run(&f, &one, &mut b, &mut Executor::new(Box::new(NamespaceBackend::new())), &Inputs::new());
    assert!(matches!(rep.outcome, TaskOutcome::Completed { summary: None }), "{:?}", rep.outcome);
    match &rep.steps[0].execution { Execution::Observed(o) => assert!(o.text.contains("TODO fix a")), o => panic!("{:?}", o) }
    assert!(b.label().starts_with("mock: ") && !b.is_real_model());
}
