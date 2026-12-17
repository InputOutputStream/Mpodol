//! The task loop (P0-33): runbook steps in order, each one `agent` (emit + repair) -> `validator` (both passes, inside the agent)
//! -> `executor` (RootDir / sandbox, validating again) -> observation, with the bench-contract tools
//! (`read_file`, `list_dir`, `write_file`, `run_cmd`, `done`; see `runbooks/bench-actions.json`).
//!
//! Two kinds of execution failure, handled differently on purpose:
//! * **The environment's answer** (file not found, not a regular file, too large, a command that exits non-zero): the action was
//!   valid and the world said no. It becomes the step's observation, is recorded in the failure cache (the most valuable kind of
//!   failure), and the runbook continues. The model is NOT asked to repair: it did nothing wrong.
//! * **A refusal** (a path that escapes its root, missing isolation, a validator mismatch inside the executor, an unsupported tool):
//!   the task stops. Nothing after it runs, no `ActionExecuted` is logged, an `Error` event says why.
//!
//! `ActionExecuted` is emitted here, after the executor succeeded; the agent loop's acceptance is not an execution.
//! Inputs (`Inputs`) come from the caller. Text observed in one step is NOT turned into an input of the next: if the model's own
//! output fed the provenance rules, they would verify nothing (open-issues P0-27).
use crate::action::{fingerprint, Action, Tool};
use crate::agent::{run_step_for_execution, StepOutcome, StepReport};
use crate::backend::Backend;
use crate::event::{ErrorRecord, EventKind, EventLog};
use crate::executor::{ExecError, Executor, Observation};
use crate::failcache::FailureCache;
use crate::provenance::Inputs;
use crate::runbook::Runbook;
use crate::sandbox::fs::FsError;

#[derive(Debug, Clone)]
pub enum Execution {
    /// The step did not reach the executor (it was surfaced).
    NotRun,
    Observed(Observation),
    /// The environment answered with an error; recorded as the observation, the task went on.
    EnvironmentError(String),
}

#[derive(Debug, Clone)]
pub struct StepRecord { pub step_id: String, pub report: StepReport, pub execution: Execution }

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskOutcome {
    /// Every step ran, or `done` was accepted and executed (its summary is carried).
    Completed { summary: Option<String> },
    /// The repair budget of a step was exhausted.
    StepSurfaced { step_id: String, last_hint: String },
    /// The executor refused an action that the validator had accepted (or isolation is missing). The task stopped.
    ExecutionRefused { step_id: String, reason: String },
}

#[derive(Debug, Clone)]
pub struct TaskReport { pub steps: Vec<StepRecord>, pub outcome: TaskOutcome, pub emissions: usize }

fn error_record(step_id: &str, intent: &str, action: &Action, code: &str, reason: String, hint: String) -> ErrorRecord {
    ErrorRecord { step_id: step_id.into(), step_intent: intent.into(), tool: Some(action.tool.as_str().into()), code: code.into(), args_fingerprint: Some(fingerprint(action)), reason, repair_hint: hint }
}

/// (code, is the environment's answer rather than a refusal)
fn classify(e: &ExecError) -> (&'static str, bool) {
    match e {
        ExecError::Fs(FsError::NotFound) => ("exec_not_found", true),
        ExecError::Fs(FsError::WrongType(_)) => ("exec_wrong_type", true),
        ExecError::Fs(FsError::TooLarge { .. }) => ("exec_too_large", true),
        ExecError::Fs(FsError::Io(_)) => ("exec_io_error", true),
        ExecError::Fs(FsError::Escape(_)) => ("exec_escape", false),
        ExecError::Fs(FsError::BadName(_)) => ("exec_bad_name", false),
        ExecError::Fs(FsError::Unsupported(_)) => ("exec_unsupported_kernel", false),
        ExecError::Rejected(_) => ("exec_rejected", false),
        ExecError::Refused(_) => ("exec_isolation_missing", false),
        ExecError::Sandbox(_) => ("exec_sandbox", false),
        ExecError::Unsupported(_) => ("exec_unsupported_tool", false),
        ExecError::Setup(_) => ("exec_setup", false),
    }
}

pub fn run_task(rb: &Runbook, backend: &mut dyn Backend, exec: &mut Executor, log: &mut EventLog, cache: &mut FailureCache, inputs: &Inputs) -> TaskReport {
    let mut steps: Vec<StepRecord> = vec![];
    let mut emissions = 0;
    for idx in 0..rb.steps.len() {
        let step = &rb.steps[idx];
        let report = run_step_for_execution(rb, idx, backend, log, cache, inputs);
        emissions += report.emissions;
        let action = match &report.outcome {
            StepOutcome::Accepted(a) => a.clone(),
            StepOutcome::Surfaced { last_hint } => {
                let outcome = TaskOutcome::StepSurfaced { step_id: step.id.clone(), last_hint: last_hint.clone() };
                steps.push(StepRecord { step_id: step.id.clone(), report, execution: Execution::NotRun });
                return TaskReport { steps, outcome, emissions };
            }
        };
        match exec.execute(rb, idx, &action, inputs, log) {
            Ok(obs) => {
                let _ = log.append(EventKind::ActionExecuted { step_id: step.id.clone(), action: action.clone() });
                cache.note_success(&action);
                let done = action.tool == Tool::Done;
                let summary = if done { Some(obs.text.clone()) } else { None };
                steps.push(StepRecord { step_id: step.id.clone(), report, execution: Execution::Observed(obs) });
                if done { return TaskReport { steps, outcome: TaskOutcome::Completed { summary }, emissions }; }
            }
            Err(e) => {
                let (code, environment) = classify(&e);
                let reason = e.to_string();
                if environment {
                    let rec = error_record(&step.id, &step.intent, &action, code, reason.clone(),
                        format!("That call was valid but failed when executed: {}. Do not repeat the same call.", reason));
                    if let Ok(ev) = log.append(EventKind::Error(rec.clone())) { cache.record_error(&rec, ev.seq); }
                    let _ = log.append(EventKind::Observation { step_id: step.id.clone(), exit_code: None, text: format!("error: {}", reason) });
                    steps.push(StepRecord { step_id: step.id.clone(), report, execution: Execution::EnvironmentError(reason) });
                } else {
                    let rec = error_record(&step.id, &step.intent, &action, code, reason.clone(), "The executor refused this action; the task was stopped.".into());
                    let _ = log.append(EventKind::Error(rec));
                    steps.push(StepRecord { step_id: step.id.clone(), report, execution: Execution::NotRun });
                    return TaskReport { steps, outcome: TaskOutcome::ExecutionRefused { step_id: step.id.clone(), reason }, emissions };
                }
            }
        }
    }
    TaskReport { steps, outcome: TaskOutcome::Completed { summary: None }, emissions }
}
