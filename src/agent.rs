//! The agent loop for one runbook step: emit, parse, veto, validate, repair.
//!
//! Plan §3.3: "if the model emits malformed action syntax, don't fail the turn —
//! re-prompt with the specific parse error once or twice before surfacing to the
//! user." Both hint sources have been shaped for this since attempt_0001:
//! `ParseError.repair_hint` and `Reject.repair_hint` are written *for the model*
//! and name the mechanism, so nothing here has to generate an explanation.
//!
//! # There is no runtime under this loop
//!
//! The sandbox (P0-6) does not exist. This loop therefore stops at **validation
//! acceptance**: it emits `ActionExecuted` when an action passes both validator
//! passes, and nothing is ever run. The event name is kept because the failure
//! cache's supersession logic keys on it, but when the runtime lands, the
//! emission point moves to *after* execution — an action can pass validation and
//! still fail on the device, and those failures are the most valuable ones to
//! cache (design doc §7).
//!
//! # Where tier 0 injects, and why it is not where the design doc said
//!
//! `docs/failure-cache-design.md` §4 puts retrieval "before action selection".
//! Tier 0 cannot do that: it keys on `args_fingerprint`, and there is no
//! fingerprint until an action exists. So tier 0's real injection point is
//! **after parse, before validation** — a veto on repetition rather than a
//! pre-emption of selection. A vetoed action is byte-identical to one that
//! already failed and has not been superseded, so the veto is sound by
//! construction. Pre-emptive injection needs tier 1 or 2, which key on step and
//! tool. This is a genuine limitation of the cheap tier, recorded rather than
//! papered over.

use crate::action::{parse_action, Action};
use crate::backend::{Backend, CompletionRequest};
use crate::event::{ErrorRecord, EventKind, EventLog};
use crate::provenance::{synthesize_action, validate_with_inputs, Inputs};
use crate::failcache::{repeated_error_rate, repeated_parse_error_rate, CacheMode, FailureCache};
use crate::grammar::compile_step;
use crate::runbook::Runbook;

/// Repairs allowed after the first emission (plan §3.3: "once or twice").
/// Total emissions per step = `MAX_REPAIRS + 1`.
pub const MAX_REPAIRS: usize = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepOutcome {
    /// Passed both validator passes. Executed only by `task::run_task` (or not at all by `run_step`, see module docs).
    Accepted(Action),
    /// Repair budget exhausted; the last hint is what the user would see.
    Surfaced { last_hint: String },
}

#[derive(Debug, Clone)]
pub struct StepReport {
    pub outcome: StepOutcome,
    /// Emissions consumed, including the first.
    pub emissions: usize,
    /// Actions vetoed by the failure cache before reaching the validator.
    pub vetoes: usize,
    /// Errors actually logged (parse failures + validator rejections).
    pub errors: usize,
}

impl StepReport {
    pub fn completed(&self) -> bool {
        matches!(self.outcome, StepOutcome::Accepted(_))
    }
}

/// Run one runbook step to acceptance or exhaustion. No provenance inputs: runbooks without `rules` behave as before.
pub fn run_step(
    rb: &Runbook,
    step_idx: usize,
    backend: &mut dyn Backend,
    log: &mut EventLog,
    cache: &mut FailureCache,
) -> StepReport {
    run_step_with_inputs(rb, step_idx, backend, log, cache, &Inputs::new())
}

/// `run_step` with the runbook/task inputs that provenance rules refer to (Item 5). A step with `llm: skip` never calls
/// the backend: the harness synthesizes the action from the runbook and still runs both validator passes on it.
pub fn run_step_with_inputs(
    rb: &Runbook,
    step_idx: usize,
    backend: &mut dyn Backend,
    log: &mut EventLog,
    cache: &mut FailureCache,
    inputs: &Inputs,
) -> StepReport {
    run_step_impl(rb, step_idx, backend, log, cache, inputs, true)
}

/// Like `run_step_with_inputs`, but acceptance is NOT announced: no `ActionExecuted` event and no `note_success` on the failure
/// cache. Used by the task loop (`task::run_task`), which emits both only after the executor has actually run the action: an
/// action can pass validation and still fail on the device, and that is the failure most worth caching (design doc section 7).
pub fn run_step_for_execution(
    rb: &Runbook,
    step_idx: usize,
    backend: &mut dyn Backend,
    log: &mut EventLog,
    cache: &mut FailureCache,
    inputs: &Inputs,
) -> StepReport {
    run_step_impl(rb, step_idx, backend, log, cache, inputs, false)
}

fn run_step_impl(
    rb: &Runbook,
    step_idx: usize,
    backend: &mut dyn Backend,
    log: &mut EventLog,
    cache: &mut FailureCache,
    inputs: &Inputs,
    announce_on_accept: bool,
) -> StepReport {
    let step = rb.step(step_idx).expect("step index must be in range").clone();
    if step.llm == crate::runbook::LlmMode::Skip {
        let fail = |log: &mut EventLog, hint: String, rec: Option<ErrorRecord>| {
            if let Some(r) = rec { let _ = log.append(EventKind::Error(r)); }
            StepReport { outcome: StepOutcome::Surfaced { last_hint: hint }, emissions: 0, vetoes: 0, errors: 1 }
        };
        let action = match synthesize_action(&step.permits[0], inputs) {
            Ok(a) => a,
            Err(e) => return fail(log, format!("llm: skip step could not be built: {}", e), None),
        };
        let _ = log.append(EventKind::ActionProposed {
            step_id: step.id.clone(),
            raw: serde_json::to_string(&action).unwrap_or_default(),
            action: Some(action.clone()),
        });
        return match validate_with_inputs(rb, step_idx, &action, inputs) {
            Ok(()) => {
                if announce_on_accept { let _ = log.append(EventKind::ActionExecuted { step_id: step.id.clone(), action: action.clone() }); }
                StepReport { outcome: StepOutcome::Accepted(action), emissions: 0, vetoes: 0, errors: 0 }
            }
            Err(rej) => {
                let rec = ErrorRecord::from_reject(&step.id, &step.intent, Some(&action), &rej);
                fail(log, rej.repair_hint, Some(rec))
            }
        };
    }
    let grammar = compile_step(&step).expect("step must compile to a grammar");

    let mut hint: Option<String> = None;
    let mut reminders: Vec<String> = vec![];
    let mut emissions = 0usize;
    let mut vetoes = 0usize;
    let mut errors = 0usize;

    for attempt in 0..=MAX_REPAIRS {
        let mut req = CompletionRequest::new(&step, &grammar, attempt);
        req.repair_hint = hint.clone();
        req.reminders = reminders.clone();

        let raw = backend.complete(&req);
        emissions += 1;

        let parsed = parse_action(&raw);
        let _ = log.append(EventKind::ActionProposed {
            step_id: step.id.clone(),
            raw: raw.clone(),
            action: parsed.as_ref().ok().cloned(),
        });

        let action = match parsed {
            Err(pe) => {
                // No Action means no fingerprint, so tier 0 cannot index this.
                // Tier 1 would be its home; tier 1 is not built.
                let rec = ErrorRecord {
                    step_id: step.id.clone(),
                    step_intent: step.intent.clone(),
                    tool: None,
                    code: "parse_error".to_string(),
                    args_fingerprint: None,
                    reason: pe.reason.clone(),
                    repair_hint: pe.repair_hint.clone(),
                };
                let _ = log.append(EventKind::Error(rec));
                errors += 1;
                hint = Some(pe.repair_hint);
                continue;
            }
            Ok(a) => a,
        };

        // Tier-0 veto. Before validation, because the whole point is to not
        // spend a validate cycle on a call we already know fails.
        if let Some(hit) = cache.lookup(&action) {
            let reminder = hit.reminder();
            // Logged as a thought, not an Error: a veto is a *prevented*
            // failure, not a new one. See `measure_cache_effect` for why that
            // choice makes the headline metric misleading on its own.
            let _ = log.append(EventKind::AgentThought {
                text: format!("failure-cache veto: {}", reminder),
            });
            vetoes += 1;
            if !reminders.contains(&reminder) {
                reminders.push(reminder.clone());
            }
            hint = Some(reminder);
            continue;
        }

        match validate_with_inputs(rb, step_idx, &action, inputs) {
            Err(rej) => {
                let rec = ErrorRecord::from_reject(&step.id, &step.intent, Some(&action), &rej);
                let ev = log
                    .append(EventKind::Error(rec.clone()))
                    .expect("log append must succeed");
                cache.record_error(&rec, ev.seq);
                errors += 1;
                hint = Some(rej.repair_hint);
            }
            Ok(()) => {
                if announce_on_accept {
                    let _ = log.append(EventKind::ActionExecuted {
                        step_id: step.id.clone(),
                        action: action.clone(),
                    });
                    cache.note_success(&action);
                }
                return StepReport {
                    outcome: StepOutcome::Accepted(action),
                    emissions,
                    vetoes,
                    errors,
                };
            }
        }
    }

    StepReport {
        outcome: StepOutcome::Surfaced {
            last_hint: hint.unwrap_or_else(|| "no action was produced".to_string()),
        },
        emissions,
        vetoes,
        errors,
    }
}

// ---------------------------------------------------------------------------
// Measurement rig (docs/failure-cache-design.md §6)
// ---------------------------------------------------------------------------

/// One run's metrics.
///
/// `repeated_error_rate` is the design doc's primary metric. The other four are
/// its guardrails, and they are not garnish: the primary metric can be driven to
/// a perfect 0.0 by a cache that is preventing nothing, because a vetoed action
/// never becomes an `Error` event. `completed` and `emissions` are what tell the
/// two cases apart.
#[derive(Debug, Clone)]
pub struct RunMetrics {
    pub scenario: String,
    pub backend_label: String,
    /// False for a stub. Carried in the struct so a table of numbers cannot be
    /// read as model results without the provenance attached.
    pub from_real_model: bool,
    pub mode: CacheMode,
    pub completed: bool,
    pub emissions: usize,
    pub vetoes: usize,
    pub errors: usize,
    pub repeated_error_rate: Option<f64>,
    /// P0-16: loops on unparseable text, which `repeated_error_rate` cannot see.
    pub repeated_parse_error_rate: Option<f64>,
    pub task_outcome: TaskOutcome,
}

/// How the task ended. A perfect-looking loop rate with a failed task is the trap
/// (see the `stubborn` scenario), so this is printed next to both rates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskOutcome {
    Completed,
    ExhaustedRepairs,
    /// Reserved: nothing aborts a run yet (no runtime, no user-cancel path).
    Aborted,
}

impl TaskOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            TaskOutcome::Completed => "completed",
            TaskOutcome::ExhaustedRepairs => "exhausted repairs",
            TaskOutcome::Aborted => "aborted",
        }
    }
}

/// Run one scenario end to end against a stub and collect metrics.
pub fn run_scenario(
    scenario: &str,
    script: &[&str],
    mode: CacheMode,
    log_path: &std::path::Path,
) -> RunMetrics {
    use crate::event::Durability;
    use crate::stub_backend::StubBackend;

    let _ = std::fs::remove_file(log_path);
    let rb = crate::runbook::example_service_restart();
    let mut backend = StubBackend::new(scenario, script);
    let (mut log, _) = EventLog::open(log_path, Durability::Relaxed).expect("open log");
    let mut cache = FailureCache::new(mode);

    let report = run_step(&rb, 0, &mut backend, &mut log, &mut cache);

    let events = EventLog::replay(log_path).expect("replay").events;
    RunMetrics {
        scenario: scenario.to_string(),
        backend_label: backend.label(),
        from_real_model: backend.is_real_model(),
        mode,
        completed: report.completed(),
        emissions: report.emissions,
        vetoes: report.vetoes,
        errors: report.errors,
        repeated_error_rate: repeated_error_rate(&events),
        repeated_parse_error_rate: repeated_parse_error_rate(&events),
        task_outcome: if report.completed() {
            TaskOutcome::Completed
        } else {
            TaskOutcome::ExhaustedRepairs
        },
    }
}

/// Every scenario, with the cache off and on. This is the comparison
/// `docs/failure-cache-design.md` §6 requires — run against a stub, so it
/// validates the mechanism and says nothing about model behaviour.
pub fn measure_cache_effect(dir: &std::path::Path) -> Vec<RunMetrics> {
    use crate::stub_backend::{
        clean, malformed_forever, malformed_then_valid, malformed_varied, repeats_then_recovers,
        stubborn,
    };
    std::fs::create_dir_all(dir).expect("create measurement dir");

    let scenarios: Vec<(&str, Vec<&'static str>)> = vec![
        ("clean", clean()),
        ("malformed_then_valid", malformed_then_valid()),
        ("repeats_then_recovers", repeats_then_recovers()),
        ("stubborn", stubborn()),
        ("malformed_forever", malformed_forever()),
        ("malformed_varied", malformed_varied()),
    ];

    let mut out = vec![];
    for (name, script) in scenarios {
        for mode in [CacheMode::Off, CacheMode::Tier0] {
            let p = dir.join(format!("{}-{}.jsonl", name, mode.as_str()));
            out.push(run_scenario(name, &script, mode, &p));
        }
    }
    out
}

/// Render the comparison as a text table, provenance included.
pub fn format_metrics(rows: &[RunMetrics]) -> String {
    let mut s = String::new();
    let synthetic = rows.iter().any(|r| !r.from_real_model);
    if synthetic {
        s.push_str(
            "!! STUB BACKEND — these numbers describe the measurement rig, not a model.\n\
             !! Emission behaviour is scripted by hand; no sampling occurs. P0-1 remains open.\n\n",
        );
    }
    s.push_str(&format!(
        "{:<22} {:<7} {:>9} {:>6} {:>6} {:>6} {:>9} {:>9}  {}\n",
        "scenario", "cache", "completed", "emits", "vetoes", "errors", "rep.err", "rep.parse", "outcome"
    ));
    for r in rows {
        let f = |v: Option<f64>| match v {
            Some(v) => format!("{:.2}", v),
            None => "n/a".to_string(),
        };
        s.push_str(&format!(
            "{:<22} {:<7} {:>9} {:>6} {:>6} {:>6} {:>9} {:>9}  {}\n",
            r.scenario,
            r.mode.as_str(),
            r.completed,
            r.emissions,
            r.vetoes,
            r.errors,
            f(r.repeated_error_rate),
            f(r.repeated_parse_error_rate),
            r.task_outcome.as_str()
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Durability;
    use crate::stub_backend::{malformed_then_valid, repeats_then_recovers, stubborn, StubBackend};

    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("mpodol-agent-{}-{}", tag, std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn fresh_log(tag: &str) -> (EventLog, std::path::PathBuf) {
        let p = tmp(tag).join("events.jsonl");
        let _ = std::fs::remove_file(&p);
        let (log, _) = EventLog::open(&p, Durability::Relaxed).unwrap();
        (log, p)
    }

    #[test]
    fn repair_loop_recovers_from_one_malformed_response() {
        let rb = crate::runbook::example_service_restart();
        let mut b = StubBackend::new("m", &malformed_then_valid());
        let (mut log, _) = fresh_log("malformed");
        let mut cache = FailureCache::new(CacheMode::Off);

        let r = run_step(&rb, 0, &mut b, &mut log, &mut cache);
        assert!(r.completed(), "loop should recover: {:?}", r.outcome);
        assert_eq!(r.emissions, 2);
        assert_eq!(r.errors, 1);

        // The hint must actually have reached the model, not just been computed.
        assert!(
            b.seen_prompts[1].contains("markdown"),
            "second prompt lacked the parse hint:\n{}",
            b.seen_prompts[1]
        );
    }

    #[test]
    fn repair_loop_recovers_from_a_semantic_rejection() {
        // The validator path carries a different hint from the parse path, and
        // it is the one that names the mechanism ("uses '..' to leave...").
        let rb = crate::runbook::example_service_restart();
        let mut b = StubBackend::new("r", &repeats_then_recovers());
        let (mut log, _) = fresh_log("semantic");
        let mut cache = FailureCache::new(CacheMode::Off);

        let r = run_step(&rb, 0, &mut b, &mut log, &mut cache);
        assert!(r.completed());
        assert!(
            b.seen_prompts[1].contains(".."),
            "validator hint not injected:\n{}",
            b.seen_prompts[1]
        );
    }

    #[test]
    fn repair_loop_surfaces_to_user_after_max_attempts() {
        let rb = crate::runbook::example_service_restart();
        let mut b = StubBackend::new("s", &stubborn());
        let (mut log, _) = fresh_log("stubborn");
        let mut cache = FailureCache::new(CacheMode::Off);

        let r = run_step(&rb, 0, &mut b, &mut log, &mut cache);
        assert!(!r.completed());
        assert_eq!(r.emissions, MAX_REPAIRS + 1, "cap is {} repairs", MAX_REPAIRS);
        match r.outcome {
            StepOutcome::Surfaced { last_hint } => assert!(!last_hint.is_empty()),
            other => panic!("expected Surfaced, got {:?}", other),
        }
    }

    #[test]
    fn cache_veto_prevents_the_second_identical_attempt_reaching_the_validator() {
        let rb = crate::runbook::example_service_restart();
        let mut b = StubBackend::new("r", &repeats_then_recovers());
        let (mut log, _) = fresh_log("veto");
        let mut cache = FailureCache::new(CacheMode::Tier0);

        let r = run_step(&rb, 0, &mut b, &mut log, &mut cache);
        assert!(r.completed());
        assert_eq!(r.vetoes, 1, "the repeated action should be vetoed");
        assert_eq!(r.errors, 1, "only the first failure is a real error");
    }

    #[test]
    fn repeated_error_rate_measured_on_vs_off() {
        let dir = tmp("measure");
        let rows = measure_cache_effect(&dir);

        let find = |s: &str, m: CacheMode| {
            rows.iter()
                .find(|r| r.scenario == s && r.mode == m)
                .unwrap_or_else(|| panic!("missing {} {:?}", s, m))
                .clone()
        };

        // The scenario the cache is supposed to help: the agent repeats itself
        // once, then recovers.
        let off = find("repeats_then_recovers", CacheMode::Off);
        let on = find("repeats_then_recovers", CacheMode::Tier0);
        assert_eq!(off.repeated_error_rate, Some(0.5), "off: {:?}", off);
        assert_eq!(on.repeated_error_rate, Some(0.0), "on: {:?}", on);
        assert!(off.completed && on.completed);
        assert_eq!(on.vetoes, 1);

        // Provenance must be attached to every row.
        assert!(rows.iter().all(|r| !r.from_real_model));
        assert!(rows.iter().all(|r| r.backend_label.starts_with("stub:")));
    }

    #[test]
    fn cache_veto_does_not_mask_a_stubborn_model() {
        // THE GUARDRAIL TEST. In the stubborn scenario the cache drives the
        // headline metric from 0.67 to a perfect 0.00 while the step fails
        // either way — because a vetoed action never becomes an Error event.
        //
        // This is the over-caution risk from docs/failure-cache-design.md §6 in
        // concrete form, and the reason that doc refuses to report the primary
        // metric alone. A metric that has never been seen to mislead has not
        // been shown to be safe.
        let dir = tmp("guardrail");
        let rows = measure_cache_effect(&dir);
        let find = |s: &str, m: CacheMode| {
            rows.iter().find(|r| r.scenario == s && r.mode == m).unwrap().clone()
        };

        let off = find("stubborn", CacheMode::Off);
        let on = find("stubborn", CacheMode::Tier0);

        assert!(off.repeated_error_rate.unwrap() > 0.5, "off: {:?}", off);
        assert_eq!(on.repeated_error_rate, Some(0.0), "on: {:?}", on);

        // ...and yet:
        assert!(!off.completed);
        assert!(!on.completed, "the task still fails — the metric improved for nothing");
        assert_eq!(on.vetoes, 2);
    }

    #[test]
    fn clean_run_reports_no_rate_rather_than_zero() {
        // 0/0 is not a rate. Reporting it as 0.0 would make a run that never
        // failed indistinguishable from one where the cache worked perfectly.
        let dir = tmp("clean");
        let rows = measure_cache_effect(&dir);
        let clean_off = rows
            .iter()
            .find(|r| r.scenario == "clean" && r.mode == CacheMode::Off)
            .unwrap();
        assert_eq!(clean_off.repeated_error_rate, None);
        assert!(clean_off.completed);
    }

    #[test]
    fn format_metrics_carries_the_stub_warning() {
        let dir = tmp("fmt");
        let rows = measure_cache_effect(&dir);
        let t = format_metrics(&rows);
        assert!(t.contains("STUB BACKEND"), "provenance warning missing:\n{}", t);
        assert!(t.contains("P0-1 remains open"));
    }

    #[test]
    fn parse_error_loops_are_visible_to_the_new_metric_and_invisible_to_the_old() {
        let dir = tmp("p016");
        let rows = measure_cache_effect(&dir);
        for mode in [CacheMode::Off, CacheMode::Tier0] {
            let f = rows
                .iter()
                .find(|r| r.scenario == "malformed_forever" && r.mode == mode)
                .unwrap();
            // PLANTED FAILURE: the old metric path reports n/a for a hard loop.
            assert_eq!(f.repeated_error_rate, None, "old metric: {:?}", f);
            // New metric: 3 identical malformed emissions -> 2 of 3 repeat.
            let r = f.repeated_parse_error_rate.expect("must not be n/a");
            assert!((r - 2.0 / 3.0).abs() < 1e-9, "got {}", r);
            assert_eq!(f.task_outcome, TaskOutcome::ExhaustedRepairs);
            assert!(!f.completed);

            let v = rows
                .iter()
                .find(|r| r.scenario == "malformed_varied" && r.mode == mode)
                .unwrap();
            assert_eq!(v.repeated_parse_error_rate, Some(0.0), "{:?}", v);
            assert_eq!(v.task_outcome, TaskOutcome::ExhaustedRepairs);
        }
    }

    #[test]
    fn clean_run_has_no_parse_rate_and_completes() {
        let rows = measure_cache_effect(&tmp("p016clean"));
        let c = rows.iter().find(|r| r.scenario == "clean").unwrap();
        assert_eq!(c.repeated_parse_error_rate, None);
        assert_eq!(c.task_outcome, TaskOutcome::Completed);
    }

    #[test]
    fn tier0_does_not_veto_parse_error_loops() {
        // Tier 0 vetoes only repeated *parsed* actions; parse loops are bounded
        // by MAX_REPAIRS, not by the cache.
        let rows = measure_cache_effect(&tmp("p016veto"));
        let f = rows
            .iter()
            .find(|r| r.scenario == "malformed_forever" && r.mode == CacheMode::Tier0)
            .unwrap();
        assert_eq!(f.vetoes, 0);
        assert_eq!(f.emissions, MAX_REPAIRS + 1);
    }
}
