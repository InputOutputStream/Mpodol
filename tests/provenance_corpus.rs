//! Item 5 acceptance: effect of provenance rules on the 576 step-mode rows of the Phase 0 corpus.
//! Inputs and rules are built from each task's `expected_args` (as the directive says). That is circular by design for the
//! FULL configuration (an upper bound, not a forecast): see docs/provenance.md before quoting any number from here.
use mpodol_core::action::{parse_action, ArgValue};
use mpodol_core::provenance::{expand_flag, is_fully_determined, synthesize_action, validate_with_inputs, Inputs};
use mpodol_core::runbook::{ArgRule, Operand, Runbook};
use mpodol_core::action::Tool;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Cfg { Baseline, Partial, Full }

/// Declared before looking at any result: the read-only flags a runbook author would plausibly list for ls/grep/wc/head/cat.
const WHITELIST: &[&str] = &["-l", "-a", "-h", "-n", "-c", "-w", "-i", "-v", "-r"];

fn is_flag(t: &str) -> bool { t.len() > 1 && t.starts_with('-') }

/// One-step runbook for one task and the inputs derived from its expected args.
fn build(tool: &str, exp: &Value, cfg: Cfg) -> (Runbook, Inputs) {
    let mut rb: Runbook = serde_json::from_str(&std::fs::read_to_string("runbooks/bench-actions.json").unwrap()).unwrap();
    let t = Tool::parse(tool).unwrap();
    rb.steps[0].permits.retain(|p| p.tool == t);
    let mut inputs = Inputs::new();
    let p = &mut rb.steps[0].permits[0];
    if cfg != Cfg::Baseline && !exp.is_null() {
        match tool {
            "read_file" | "list_dir" => { inputs.insert("path".into(), exp["path"].as_str().unwrap().into()); p.rules.insert("path".into(), vec![ArgRule::EqualsInput { input: "path".into() }]); }
            "write_file" => {
                inputs.insert("path".into(), exp["path"].as_str().unwrap().into());
                inputs.insert("content".into(), exp["content"].as_str().unwrap().into());
                p.rules.insert("path".into(), vec![ArgRule::EqualsInput { input: "path".into() }]);
                p.rules.insert("content".into(), vec![ArgRule::EqualsInput { input: "content".into() }]);
            }
            "run_cmd" => {
                let argv: Vec<&str> = exp["argv"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
                let flags: Vec<String> = argv[1..].iter().filter(|a| is_flag(a)).map(|s| s.to_string()).collect();
                let mut ops = vec![];
                for (i, o) in argv[1..].iter().filter(|a| !is_flag(a)).enumerate() { inputs.insert(format!("op{}", i), o.to_string()); ops.push(Operand::Input(format!("op{}", i))); }
                p.argv0_allow = vec![argv[0].to_string()];
                let (allowed, required) = if cfg == Cfg::Full { (flags.clone(), flags) } else { (WHITELIST.iter().map(|s| s.to_string()).collect(), vec![]) };
                p.rules.insert("argv".into(), vec![ArgRule::AllowedFlags { allowed, required }, ArgRule::OperandOrder { operands: ops }]);
            }
            _ => {}
        }
    }
    (rb, inputs)
}

fn cleanup(raw: &str) -> String { let t = raw.trim(); t.strip_suffix("[end of text]").unwrap_or(t).trim().to_string() }

/// Error kind of a wrong-but-valid action, from (expected, got) only. Independent of the validator under test.
fn kind(tool: &str, exp: &Value, got: &BTreeMap<String, ArgValue>) -> &'static str {
    let s = |k: &str| got.get(k).and_then(|v| v.as_str()).map(String::from);
    match tool {
        "write_file" => {
            if s("path").as_deref() != exp["path"].as_str() { return "path_mutated"; }
            let (e, g) = (exp["content"].as_str().unwrap(), s("content").unwrap_or_default());
            if g.to_lowercase() == e.to_lowercase() { "content_case" } else { "content_invented" }
        }
        "read_file" | "list_dir" => "path_mutated",
        "run_cmd" => {
            let strs = |v: &Vec<ArgValue>| v.iter().filter_map(|x| x.as_str().map(String::from)).collect::<Vec<_>>();
            let e: Vec<String> = exp["argv"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
            let g = match got.get("argv") { Some(ArgValue::List(l)) => strs(l), _ => vec![] };
            let split = |v: &[String]| -> (Vec<String>, Vec<String>) { (v[1..].iter().filter(|a| is_flag(a)).cloned().collect(), v[1..].iter().filter(|a| !is_flag(a)).cloned().collect()) };
            let ((fe, oe), (fg, og)) = (split(&e), split(&g));
            if oe == og {
                let (se, sg): (std::collections::BTreeSet<_>, std::collections::BTreeSet<_>) = (fe.iter().flat_map(|f| expand_flag(f)).collect(), fg.iter().flat_map(|f| expand_flag(f)).collect());
                return if sg.is_superset(&se) && sg != se { "added_flag" } else if sg.is_subset(&se) && sg != se { "dropped_flag" } else if sg == se { "flag_equivalent" } else { "flag_replaced" };
            }
            let (mut a, mut b) = (oe.clone(), og.clone()); a.sort(); b.sort();
            if a == b { "swapped_operands" } else if b.iter().all(|x| oe.contains(x)) && og.len() < oe.len() { "dropped_operand" } else { "mutated_operand" }
        }
        _ => "other",
    }
}

#[derive(Default, Clone)]
struct Tally { total: usize, caught: usize }

fn evaluate(cfg: Cfg) -> (BTreeMap<&'static str, Tally>, usize, usize, Vec<String>) {
    let text = std::fs::read_to_string("fixtures/phase0-real-outputs.jsonl").unwrap();
    let mut by: BTreeMap<&'static str, Tally> = BTreeMap::new();
    let (mut correct, mut false_alarms) = (0, 0);
    let mut missed = vec![];
    for line in text.lines() {
        let r: Value = serde_json::from_str(line).unwrap();
        if r["mode"] != "step" { continue; }
        let tool = r["expected_tool"].as_str().unwrap();
        let (rb, inputs) = build(tool, &r["expected_args"], cfg);
        let action = parse_action(&cleanup(r["raw"].as_str().unwrap())).expect("step rows are all valid JSON actions");
        let accepted = validate_with_inputs(&rb, 0, &action, &inputs).is_ok();
        if r["l2"].as_bool().unwrap() {
            correct += 1;
            if !accepted { false_alarms += 1; println!("FALSE ALARM [{:?}] {} {} {}", cfg, r["model"], r["task_id"], r["raw"]); }
        } else if !r["expected_args"].is_null() || tool == "done" {
            let k = kind(tool, &r["expected_args"], &action.args);
            let t = by.entry(k).or_default();
            t.total += 1;
            if !accepted { t.caught += 1; } else { missed.push(format!("{} | {} | exp={} got={}", k, r["model"], r["expected_args"], serde_json::to_string(&action.args).unwrap())); }
        }
    }
    (by, correct, false_alarms, missed)
}

fn report(cfg: Cfg) -> (BTreeMap<&'static str, Tally>, usize, usize, Vec<String>) {
    let (by, correct, fa, missed) = evaluate(cfg);
    let (tot, caught): (usize, usize) = by.values().fold((0, 0), |a, t| (a.0 + t.total, a.1 + t.caught));
    println!("\n=== {:?}: wrong rows caught {}/{}; correct rows accepted {}/{} (false alarms {}) ===", cfg, caught, tot, correct - fa, correct, fa);
    for (k, t) in &by { println!("  {:<18} caught {:>2} / {:>2}   missed {:>2}", k, t.caught, t.total, t.total - t.caught); }
    (by, correct, fa, missed)
}

#[test]
fn provenance_on_the_corpus() {
    let (b, c0, fa0, _) = report(Cfg::Baseline);
    assert_eq!(fa0, 0);
    assert_eq!(b.values().map(|t| t.caught).sum::<usize>(), 0, "baseline: the structural validator alone catches none of these");

    let (p, c1, fa1, missed_p) = report(Cfg::Partial);
    let (f, c2, fa2, missed_f) = report(Cfg::Full);
    assert_eq!((c0, c1, c2), (505, 505, 505), "505 correct step-mode rows");
    assert_eq!(fa1, 0, "PARTIAL must accept every correct row");
    assert_eq!(fa2, 0, "FULL must accept every correct row");

    println!("\nMISSED under PARTIAL ({}):", missed_p.len()); for m in &missed_p { println!("  {}", m); }
    println!("\nMISSED under FULL ({}):", missed_f.len()); for m in &missed_f { println!("  {}", m); }

    // Pinned results (a corrupted rule changes these numbers and fails here).
    let pin = |m: &BTreeMap<&'static str, Tally>| m.iter().map(|(k, t)| format!("{}:{}/{}", k, t.caught, t.total)).collect::<Vec<_>>().join(" ");
    println!("\nPIN partial: {}\nPIN full:    {}", pin(&p), pin(&f));
    assert_eq!(pin(&p), PIN_PARTIAL);
    assert_eq!(pin(&f), PIN_FULL);
}

const PIN_PARTIAL: &str = "added_flag:1/11 content_case:4/4 content_invented:33/33 dropped_flag:0/7 dropped_operand:7/7 mutated_operand:2/2 swapped_operands:7/7";
const PIN_FULL: &str = "added_flag:11/11 content_case:4/4 content_invented:33/33 dropped_flag:7/7 dropped_operand:7/7 mutated_operand:2/2 swapped_operands:7/7";

/// Which of the 72 stand-in tasks need no model call, and does the synthesized action equal the expected one?
#[test]
fn llm_skip_finding() {
    let tasks: Vec<Value> = serde_json::from_str(&std::fs::read_to_string("fixtures/phase0-tasks.json").unwrap()).unwrap();
    for cfg in [Cfg::Partial, Cfg::Full] {
        let mut by: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        let (mut det, mut exact) = (0, 0);
        for t in &tasks {
            let tool = t["expected_tool"].as_str().unwrap();
            let (rb, inputs) = build(tool, &t["expected_args"], cfg);
            let p = &rb.steps[0].permits[0];
            let e = by.entry(tool.to_string()).or_default();
            e.0 += 1;
            if is_fully_determined(p) {
                det += 1; e.1 += 1;
                let a = synthesize_action(p, &inputs).unwrap();
                let want: BTreeMap<String, Value> = t["expected_args"].as_object().unwrap().clone().into_iter().collect();
                let got: BTreeMap<String, Value> = a.args.iter().map(|(k, v)| (k.clone(), serde_json::to_value(v).unwrap())).collect();
                if want == got { exact += 1; }
                // the synthesized action must also pass both validation passes
                validate_with_inputs(&rb, 0, &a, &inputs).expect("synthesized action must validate");
            }
        }
        println!("\nllm: skip candidates [{:?}]: {}/{} tasks fully determined, {} synthesize to exactly the expected action", cfg, det, tasks.len(), exact);
        for (k, (n, d)) in &by { println!("  {:<10} {:>2} tasks, {:>2} need no model", k, n, d); }
        assert_eq!(det, exact);
    }
}
