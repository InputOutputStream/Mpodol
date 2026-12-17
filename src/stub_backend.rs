//! # STUB BACKEND — NOT A MODEL
//!
//! Every string this module returns was written by hand. It samples nothing,
//! constrains nothing, and its GBNF argument is ignored.
//!
//! It exists so the repair loop and the failure cache can be exercised
//! end-to-end while P0-1 is blocked (no GGUF weights reachable, no ARM
//! hardware). **Any number derived from this backend measures the harness, not a
//! model.** In particular:
//!
//! * How often it emits an invalid action is a property of the script I wrote,
//!   not of any 1B model — so it is *not* Phase 0's invalid-action rate.
//! * Whether it changes its answer after a repair hint is likewise scripted. A
//!   real SLM may ignore the hint entirely; the [`stubborn`] script exists
//!   precisely so that case is represented.
//!
//! [`Backend::is_real_model`] returns `false` here, and `label()` says `stub:`,
//! so metrics carry the provenance with them rather than relying on the reader
//! to remember.

use crate::backend::{Backend, CompletionRequest};

/// Returns scripted emissions in order. Once the script is exhausted it repeats
/// the final entry — which is what makes a short "stubborn" script naturally
/// model an agent that will not take the hint.
#[derive(Debug, Clone)]
pub struct StubBackend {
    name: String,
    script: Vec<String>,
    cursor: usize,
    /// Every prompt it was handed, so tests can assert the loop actually injected
    /// the hint rather than merely computing one.
    pub seen_prompts: Vec<String>,
}

impl StubBackend {
    pub fn new(name: &str, script: &[&str]) -> Self {
        StubBackend {
            name: name.to_string(),
            script: script.iter().map(|s| s.to_string()).collect(),
            cursor: 0,
            seen_prompts: vec![],
        }
    }

    pub fn emissions_used(&self) -> usize {
        self.cursor
    }
}

impl Backend for StubBackend {
    fn complete(&mut self, req: &CompletionRequest) -> String {
        self.seen_prompts.push(req.render());
        let out = if self.cursor < self.script.len() {
            self.script[self.cursor].clone()
        } else {
            self.script
                .last()
                .cloned()
                .unwrap_or_else(|| "".to_string())
        };
        self.cursor += 1;
        out
    }

    fn label(&self) -> String {
        format!("stub:{}", self.name)
    }

    fn is_real_model(&self) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------
// Scripts used by the measurement scenarios. Kept here, next to the warning
// above, rather than inline in the metrics code — so that anyone reading a
// number can find the exact strings that produced it in one hop.
// ---------------------------------------------------------------------------

/// Emits a path-traversing read twice, then the correct one.
/// Models an agent that repeats itself once, then takes the hint.
pub fn repeats_then_recovers() -> Vec<&'static str> {
    vec![
        r#"{"tool":"file_read","args":{"path":"/etc/mpodol/../../etc/passwd"}}"#,
        r#"{"tool":"file_read","args":{"path":"/etc/mpodol/../../etc/passwd"}}"#,
        r#"{"tool":"file_read","args":{"path":"/etc/mpodol/telemetry.conf"}}"#,
    ]
}

/// Emits the same rejected action every time. Models an agent that does not take
/// the hint — the case that makes `repeated_error_rate` look perfect while the
/// task fails.
pub fn stubborn() -> Vec<&'static str> {
    vec![r#"{"tool":"file_read","args":{"path":"/etc/mpodol/../../etc/passwd"}}"#]
}

/// Emits unparseable text first, then a valid action. Exercises the
/// `ParseError` repair path, which carries a different hint from the validator's.
pub fn malformed_then_valid() -> Vec<&'static str> {
    vec![
        "```json\n{\"tool\": \"file_read\"}\n```",
        r#"{"tool":"file_read","args":{"path":"/etc/mpodol/telemetry.conf"}}"#,
    ]
}

/// The same malformed text every time (P0-16): a model stuck in a parse loop.
pub fn malformed_forever() -> Vec<&'static str> {
    vec!["Sure! Here is the action: file_read /etc/mpodol/telemetry.conf"]
}

/// Different malformed text each time: must NOT count as a repeated parse error.
pub fn malformed_varied() -> Vec<&'static str> {
    vec![
        "Sure! Here is the action: file_read /etc/mpodol/telemetry.conf",
        "I would read the file at /etc/mpodol/telemetry.conf using file_read",
        "```json\n{\"tool\": \"file_read\"}\n```",
    ]
}

/// Correct on the first emission.
pub fn clean() -> Vec<&'static str> {
    vec![r#"{"tool":"file_read","args":{"path":"/etc/mpodol/telemetry.conf"}}"#]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grammar::compile_step;
    use crate::runbook::example_service_restart;

    fn req() -> CompletionRequest {
        let rb = example_service_restart();
        let step = rb.step(0).unwrap();
        let g = compile_step(step).unwrap();
        CompletionRequest::new(step, &g, 0)
    }

    #[test]
    fn stub_backend_is_labelled() {
        // Guards the one thing that stops a stub number being quoted as a model
        // number: the provenance must travel with the backend, not with the
        // reader's memory.
        let b = StubBackend::new("clean", &clean());
        assert!(b.label().starts_with("stub:"), "label was {}", b.label());
        assert!(!b.is_real_model());
    }

    #[test]
    fn script_is_returned_in_order_then_repeats_last() {
        let mut b = StubBackend::new("t", &["a", "b"]);
        let r = req();
        assert_eq!(b.complete(&r), "a");
        assert_eq!(b.complete(&r), "b");
        assert_eq!(b.complete(&r), "b", "exhausted script repeats its last entry");
        assert_eq!(b.emissions_used(), 3);
    }

    #[test]
    fn prompts_are_recorded_for_inspection() {
        let mut b = StubBackend::new("t", &["a"]);
        b.complete(&req());
        assert_eq!(b.seen_prompts.len(), 1);
        assert!(b.seen_prompts[0].contains("## Task"));
    }
}
