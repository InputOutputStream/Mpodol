//! The model boundary: what the agent loop hands to an inference backend, and
//! what it expects back.
//!
//! Kept deliberately narrow. The loop must not care whether the other side is
//! llama.cpp, a stub, or a replayed transcript — which is also what makes the
//! on/off cache comparison honest, since both arms drive the identical interface.

use crate::grammar::CompiledGrammar;
use crate::runbook::Step;

/// One request for a single action emission.
#[derive(Debug, Clone)]
pub struct CompletionRequest {
    pub step_id: String,
    pub step_intent: String,
    /// The step-scoped grammar. A real backend passes this to llama.cpp as a
    /// GBNF constraint; a stub ignores it. The loop always supplies it, so that
    /// turning grammar constraint off is a backend decision that can be measured,
    /// never a silent difference in what the loop does.
    pub grammar: String,
    pub permitted_tools: Vec<String>,
    /// The specific error from the previous emission, if this is a repair turn.
    pub repair_hint: Option<String>,
    /// Failure-cache reminders (design doc §4). Capped at
    /// [`MAX_REMINDERS`] before it gets here.
    pub reminders: Vec<String>,
    /// 0 for the first emission at this step, then 1, 2, ... for repairs.
    pub attempt: usize,
}

/// Hard cap on injected reminders (design doc §4). On a 2K-context model a third
/// reminder costs more task context than it can plausibly save.
pub const MAX_REMINDERS: usize = 2;

impl CompletionRequest {
    pub fn new(step: &Step, grammar: &CompiledGrammar, attempt: usize) -> Self {
        CompletionRequest {
            step_id: step.id.clone(),
            step_intent: step.intent.clone(),
            grammar: grammar.gbnf.clone(),
            permitted_tools: step.permits.iter().map(|p| p.tool.as_str().to_string()).collect(),
            repair_hint: None,
            reminders: vec![],
            attempt,
        }
    }

    /// Render the prompt text.
    ///
    /// Reminders and repair hints go in a scratchpad block, kept separate from
    /// the transcript (plan §3.5). A reminder written into the transcript would
    /// be replayed and re-summarized forever, and would eventually read as
    /// something the *user* said.
    pub fn render(&self) -> String {
        let mut s = String::new();
        s.push_str("## Task\n");
        s.push_str(&self.step_intent);
        s.push_str("\n\n## Permitted tools at this step\n");
        s.push_str(&self.permitted_tools.join(", "));
        s.push_str("\n\n## Scratchpad\n");
        if self.reminders.is_empty() && self.repair_hint.is_none() {
            s.push_str("(nothing yet)\n");
        }
        for r in self.reminders.iter().take(MAX_REMINDERS) {
            s.push_str("- ");
            s.push_str(r);
            s.push('\n');
        }
        if let Some(h) = &self.repair_hint {
            s.push_str("- Your last emission was not accepted. ");
            s.push_str(h);
            s.push('\n');
        }
        s.push_str("\n## Output\nEmit exactly one JSON action object and nothing else.\n");
        s
    }
}

/// An inference backend. One method, because the loop needs exactly one thing.
pub trait Backend {
    /// The raw emission. May be malformed — that is the repair loop's problem,
    /// and pushing parse failures into the backend would hide the very thing
    /// Phase 0 is meant to measure.
    fn complete(&mut self, req: &CompletionRequest) -> String;

    /// Identifies the backend in metrics and logs. **A backend that is not a
    /// real model must say so here**, so no figure derived from it can be quoted
    /// as a model measurement by accident.
    fn label(&self) -> String;

    /// False for anything whose outputs are scripted rather than sampled.
    fn is_real_model(&self) -> bool;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grammar::compile_step;
    use crate::runbook::example_service_restart;

    #[test]
    fn render_includes_task_and_tools() {
        let rb = example_service_restart();
        let step = rb.step(1).unwrap();
        let g = compile_step(step).unwrap();
        let req = CompletionRequest::new(step, &g, 0);
        let p = req.render();
        assert!(p.contains("Restart the telemetry agent service."));
        assert!(p.contains("shell_exec"));
        assert!(p.contains("(nothing yet)"));
    }

    #[test]
    fn reminders_are_capped() {
        let rb = example_service_restart();
        let step = rb.step(0).unwrap();
        let g = compile_step(step).unwrap();
        let mut req = CompletionRequest::new(step, &g, 0);
        req.reminders = vec!["one".into(), "two".into(), "three".into()];
        let p = req.render();
        assert!(p.contains("one") && p.contains("two"));
        assert!(!p.contains("three"), "MAX_REMINDERS not enforced:\n{}", p);
    }

    #[test]
    fn repair_hint_is_rendered_verbatim() {
        let rb = example_service_restart();
        let step = rb.step(0).unwrap();
        let g = compile_step(step).unwrap();
        let mut req = CompletionRequest::new(step, &g, 1);
        req.repair_hint = Some("Stay within /etc/mpodol/.".into());
        assert!(req.render().contains("Stay within /etc/mpodol/."));
    }
}
