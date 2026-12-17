//! Provenance-aware validation (Item 5; docs/provenance.md).
//!
//! The Phase 0 finding: after constrained decoding the remaining errors are *fidelity* errors (`"Hello World"` for
//! `"hello world"`, `grep` operands swapped, a flag added or dropped), which a schema check cannot see. A runbook step can
//! declare where an argument's value comes from (`ArgRule`); this second pass, independent of the grammar, enforces it.
use crate::action::{Action, ArgKind, ArgValue};
use crate::runbook::{ArgRule, LlmMode, Operand, Permit, Runbook};
use crate::validate::{validate, Reject, RejectCode};
use std::collections::{BTreeMap, BTreeSet};

/// Runbook/task inputs by name. They must come from somewhere the model did not write (a form, a previous step's
/// observation, the operator): if the model itself produced them, checking against them proves nothing.
pub type Inputs = BTreeMap<String, String>;

/// Expand `-la` into `{-l, -a}`; long flags and anything else stay whole. `-` alone and non-flags yield nothing.
pub fn expand_flag(tok: &str) -> Vec<String> {
    if tok.len() < 2 || !tok.starts_with('-') { return vec![]; }
    if tok.starts_with("--") { return vec![tok.to_string()]; }
    if tok[1..].chars().all(|c| c.is_ascii_alphabetic()) { return tok[1..].chars().map(|c| format!("-{}", c)).collect(); }
    vec![tok.to_string()]
}
fn expand_all<'a, I: IntoIterator<Item = &'a String>>(it: I) -> BTreeSet<String> { it.into_iter().flat_map(|t| expand_flag(t)).collect() }

/// Structure + bounds (existing pass), then provenance (this pass).
pub fn validate_with_inputs(rb: &Runbook, step_idx: usize, action: &Action, inputs: &Inputs) -> Result<(), Reject> {
    validate(rb, step_idx, action)?;
    validate_provenance(rb, step_idx, action, inputs)
}

fn q(s: &str) -> String { format!("{:?}", s) }

fn input<'a>(inputs: &'a Inputs, name: &str) -> Result<&'a String, Reject> {
    inputs.get(name).ok_or_else(|| Reject::new(
        RejectCode::InputMissing,
        format!("runbook declares input {:?} but the harness did not supply it", name),
        "(harness error, not the model's) a declared input is missing.".into(),
    ))
}

fn operand_value(o: &Operand, inputs: &Inputs) -> Result<String, Reject> {
    match o { Operand::Literal(s) => Ok(s.clone()), Operand::Input(n) => input(inputs, n).cloned() }
}

pub fn validate_provenance(rb: &Runbook, step_idx: usize, action: &Action, inputs: &Inputs) -> Result<(), Reject> {
    let Some(step) = rb.steps.get(step_idx) else { return Ok(()) };
    let Some(permit) = step.permit_for(action.tool) else { return Ok(()) };
    for (arg, rules) in &permit.rules {
        let Some(got) = action.args.get(arg) else { continue }; // a missing argument is the syntactic pass's finding
        // Operand rule (if any) is needed first: it decides which argv elements are flags.
        let operands: Option<Vec<String>> = match rules.iter().find_map(|r| if let ArgRule::OperandOrder { operands } = r { Some(operands) } else { None }) {
            Some(ops) => Some(ops.iter().map(|o| operand_value(o, inputs)).collect::<Result<Vec<_>, _>>()?),
            None => None,
        };
        for rule in rules {
            match rule {
                ArgRule::Fixed { value } => {
                    if got != value {
                        return Err(Reject::new(RejectCode::ProvenanceMismatch, format!("argument {:?} is {:?}, the runbook fixes it to {:?}", arg, got, value),
                            format!("Argument \"{}\" must be exactly {}.", arg, show(value))));
                    }
                }
                ArgRule::EqualsInput { input: name } => {
                    let want = input(inputs, name)?;
                    if got.as_str() != Some(want.as_str()) {
                        return Err(Reject::new(RejectCode::ProvenanceMismatch, format!("argument {:?} is {:?}, must equal input {:?} = {:?}", arg, got, name, want),
                            format!("Argument \"{}\" must be exactly {}, copied character for character: same capitalization, same punctuation, nothing added or removed.", arg, q(want))));
                    }
                }
                ArgRule::OneOf { values } => {
                    if !values.iter().any(|v| got.as_str() == Some(v.as_str())) {
                        return Err(Reject::new(RejectCode::ProvenanceMismatch, format!("argument {:?} is {:?}, not one of {:?}", arg, got, values),
                            format!("Argument \"{}\" must be one of: {}.", arg, values.iter().map(|v| q(v)).collect::<Vec<_>>().join(", "))));
                    }
                }
                ArgRule::AllowedFlags { allowed, required } => {
                    let items = argv_items(arg, got)?;
                    let (flags, _) = classify(&items, operands.as_deref());
                    let present = expand_all(flags.iter());
                    let ok_set = expand_all(allowed.iter());
                    if let Some(bad) = present.difference(&ok_set).next() {
                        return Err(Reject::new(RejectCode::FlagNotAllowed, format!("flag {} is not allowed (allowed: {:?})", bad, allowed),
                            if allowed.is_empty() { format!("This command takes no flags; remove {}.", bad) } else { format!("Flag {} is not permitted here; the only permitted flags are: {}.", bad, allowed.join(" ")) }));
                    }
                    let need = expand_all(required.iter());
                    if let Some(miss) = need.difference(&present).next() {
                        return Err(Reject::new(RejectCode::FlagMissing, format!("required flag {} is missing", miss),
                            format!("The command must include the flag(s): {}.", required.join(" "))));
                    }
                }
                ArgRule::OperandOrder { .. } => {
                    let items = argv_items(arg, got)?;
                    let want = operands.as_deref().unwrap_or(&[]);
                    if let (_, Err(why)) = classify(&items, Some(want)) {
                        return Err(Reject::new(RejectCode::OperandMismatch, format!("operands of {:?}: {}", arg, why),
                            format!("After the command and its flags, the arguments must be exactly, in this order: {}.", want.iter().map(|o| q(o)).collect::<Vec<_>>().join(" "))));
                    }
                }
            }
        }
    }
    Ok(())
}

fn show(v: &ArgValue) -> String { serde_json::to_string(v).unwrap_or_else(|_| format!("{:?}", v)) }

fn argv_items(arg: &str, got: &ArgValue) -> Result<Vec<String>, Reject> {
    match got {
        ArgValue::List(l) => Ok(l.iter().filter_map(|x| x.as_str().map(String::from)).collect()),
        _ => Err(Reject::new(RejectCode::ArgType, format!("argument {:?} is not a list", arg), format!("Argument \"{}\" must be a list of strings.", arg))),
    }
}

/// Split `argv[1..]` into flags and operands. With declared operands, an element equal to the next expected operand is an
/// operand even if it starts with `-`; one that equals a *later* expected operand is an ordering error; any other element
/// starting with `-` is a flag; any other is an unexpected operand. Without declared operands, `-x` elements are flags.
fn classify(items: &[String], expected: Option<&[String]>) -> (Vec<String>, Result<(), String>) {
    let mut flags = vec![];
    let rest = if items.is_empty() { &items[..] } else { &items[1..] };
    let Some(exp) = expected else {
        for e in rest { if expand_flag(e).len() > 0 { flags.push(e.clone()); } }
        return (flags, Ok(()));
    };
    let mut pos = 0;
    let mut verdict: Result<(), String> = Ok(());
    for e in rest {
        if pos < exp.len() && *e == exp[pos] { pos += 1; continue; }
        if verdict.is_ok() && exp[pos.min(exp.len())..].contains(e) {
            verdict = Err(format!("{:?} appears before {:?}", e, exp[pos]));
            continue;
        }
        if e.len() > 1 && e.starts_with('-') { flags.push(e.clone()); continue; }
        if verdict.is_ok() { verdict = Err(format!("unexpected element {:?}", e)); }
    }
    if verdict.is_ok() && pos < exp.len() { verdict = Err(format!("missing operand {:?}", exp[pos])); }
    (flags, verdict)
}

// ---------------------------------------------------------------- lint and llm: skip

pub fn lint_rules(step_id: &str, p: &Permit, errs: &mut Vec<String>) {
    let specs = p.tool.args();
    for (arg, rules) in &p.rules {
        let Some(spec) = specs.iter().find(|s| s.name == arg) else {
            errs.push(format!("step {:?}: rule on unknown argument {:?} of {}", step_id, arg, p.tool.as_str()));
            continue;
        };
        for r in rules {
            let argv = spec.kind == ArgKind::Argv;
            match r {
                ArgRule::AllowedFlags { allowed, required } => {
                    if !argv { errs.push(format!("step {:?}: allowed_flags on {:?} which is not an argv argument", step_id, arg)); }
                    if allowed.iter().chain(required.iter()).any(|f| expand_flag(f).is_empty()) { errs.push(format!("step {:?}: allowed_flags entries must be flags starting with '-'", step_id)); }
                    if !expand_all(required.iter()).is_subset(&expand_all(allowed.iter())) { errs.push(format!("step {:?}: required flags must be a subset of allowed flags", step_id)); }
                }
                ArgRule::OperandOrder { operands } => {
                    if !argv { errs.push(format!("step {:?}: operand_order on {:?} which is not an argv argument", step_id, arg)); }
                    if operands.is_empty() { errs.push(format!("step {:?}: operand_order with no operands (use allowed_flags to forbid extras)", step_id)); }
                }
                ArgRule::OneOf { values } => {
                    if argv { errs.push(format!("step {:?}: one_of does not apply to an argv argument", step_id)); }
                    if values.is_empty() { errs.push(format!("step {:?}: one_of with no values can never match", step_id)); }
                }
                ArgRule::EqualsInput { input } => {
                    if argv { errs.push(format!("step {:?}: equals_input does not apply to an argv argument; use operand_order", step_id)); }
                    if input.trim().is_empty() { errs.push(format!("step {:?}: equals_input with an empty input name", step_id)); }
                }
                ArgRule::Fixed { value } => {
                    let is_list = matches!(value, ArgValue::List(_));
                    if is_list != argv { errs.push(format!("step {:?}: fixed value type does not match argument {:?}", step_id, arg)); }
                }
            }
        }
    }
}

/// Every argument of the permitted tool has its value determined by the runbook: no free choice is left for a model.
pub fn is_fully_determined(p: &Permit) -> bool {
    p.tool.args().iter().all(|spec| {
        let rules = p.rules.get(spec.name).map(|v| v.as_slice()).unwrap_or(&[]);
        if rules.iter().any(|r| matches!(r, ArgRule::Fixed { .. } | ArgRule::EqualsInput { .. })) { return true; }
        spec.kind == ArgKind::Argv
            && p.argv0_allow.len() == 1
            && rules.iter().any(|r| matches!(r, ArgRule::AllowedFlags { allowed, required } if expand_all(allowed.iter()) == expand_all(required.iter())))
            && rules.iter().any(|r| matches!(r, ArgRule::OperandOrder { .. }))
    })
}

/// The `llm: skip` path: build the action from the runbook and its inputs, no model call.
pub fn synthesize_action(p: &Permit, inputs: &Inputs) -> Result<Action, String> {
    if !is_fully_determined(p) { return Err("not every argument is determined by the runbook".into()); }
    let mut args = BTreeMap::new();
    for spec in p.tool.args() {
        let rules = &p.rules[spec.name];
        let v = if let Some(ArgRule::Fixed { value }) = rules.iter().find(|r| matches!(r, ArgRule::Fixed { .. })) { value.clone() }
        else if let Some(ArgRule::EqualsInput { input }) = rules.iter().find(|r| matches!(r, ArgRule::EqualsInput { .. })) {
            ArgValue::Str(inputs.get(input).ok_or_else(|| format!("input {:?} not supplied", input))?.clone())
        } else {
            let mut items = vec![ArgValue::Str(p.argv0_allow[0].clone())];
            for r in rules { if let ArgRule::AllowedFlags { required, .. } = r { items.extend(required.iter().cloned().map(ArgValue::Str)); } }
            for r in rules { if let ArgRule::OperandOrder { operands } = r {
                for o in operands { items.push(ArgValue::Str(match o { Operand::Literal(s) => s.clone(), Operand::Input(n) => inputs.get(n).ok_or_else(|| format!("input {:?} not supplied", n))?.clone() })); }
            } }
            ArgValue::List(items)
        };
        args.insert(spec.name.to_string(), v);
    }
    Ok(Action { tool: p.tool, args })
}

pub fn step_skips_model(rb: &Runbook, step_idx: usize) -> bool { rb.steps.get(step_idx).map(|s| s.llm == LlmMode::Skip).unwrap_or(false) }
