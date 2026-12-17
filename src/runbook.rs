//! Runbooks: the narrow, auditable mode the directive (§5) calls the product's
//! core value.
//!
//! A runbook is an ordered list of steps. Each step declares a **contract**: the
//! tools permitted *at that step* and the bounds on their arguments. That
//! contract is the single source of truth read by two independent consumers:
//!
//!   * `grammar.rs`  — compiles it into a step-scoped GBNF grammar (prevention)
//!   * `validate.rs` — enforces it as a separate semantic pass (detection)
//!
//! One declaration, two enforcement layers. The layers must not share
//! enforcement code (see `validate.rs` header for why), but they must not be
//! able to disagree about *what* the operator authorized — hence one struct.

use crate::action::Tool;
use crate::action::ArgValue;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Runbook {
    pub name: String,
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub id: String,
    /// Human-readable intent. Goes in the prompt, and into the failure-cache
    /// similarity query (§3) as the task context.
    pub intent: String,
    pub permits: Vec<Permit>,
    /// `skip`: no model call, the harness synthesizes the action (see `LlmMode`). Default `call`.
    #[serde(default)]
    pub llm: LlmMode,
}

/// Where an argument's value comes from and how it is checked (Item 5, docs/provenance.md). Checked by the second
/// validation pass (`provenance::validate_provenance`), independent of the grammar. Several rules may apply to one argument.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ArgRule {
    /// Harness-supplied literal: the value must be exactly this.
    Fixed { value: ArgValue },
    /// Must equal the runbook/task input of that name, byte for byte (case, punctuation, spacing).
    EqualsInput { input: String },
    /// Must be one of these strings.
    OneOf { values: Vec<String> },
    /// For an `argv` argument: every flag present must be in `allowed`; every flag in `required` must be present.
    /// Short clusters are expanded (`-la` = `-l` + `-a`). An empty `allowed` with an empty `required` means "no flags".
    AllowedFlags {
        allowed: Vec<String>,
        #[serde(default)]
        required: Vec<String>,
    },
    /// For an `argv` argument: the non-flag elements after argv0 must be exactly these, in this order.
    OperandOrder { operands: Vec<Operand> },
}

/// One expected operand: the value of a named input, or a literal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operand {
    Input(String),
    Literal(String),
}

/// Whether a step calls the model. `skip` is only valid when every argument of the single permitted tool is determined by
/// the runbook (fixed values or declared inputs): the harness then builds the action itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmMode {
    #[default]
    Call,
    Skip,
}

/// One permitted tool at one step, with its argument bounds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Permit {
    pub tool: Tool,

    /// Absolute directory prefixes that `Path` arguments must stay under.
    /// Empty = unconstrained, which the grammar compiler warns about because it
    /// means the semantic pass is the only guard left.
    #[serde(default)]
    pub path_roots: Vec<String>,

    /// Permitted argv0 values for a `Shell` argument. Empty = unconstrained.
    #[serde(default)]
    pub argv0_allow: Vec<String>,

    /// Permitted hosts for a `Url` argument. Empty = unconstrained.
    #[serde(default)]
    pub host_allow: Vec<String>,

    /// Byte ceiling on `Text` arguments.
    #[serde(default)]
    pub max_text_bytes: Option<usize>,

    /// Ceiling on any `Int` argument named `timeout_ms`.
    #[serde(default)]
    pub max_timeout_ms: Option<u64>,

    /// Max elements of an `Argv` argument (None = 7, the stand-in contract).
    #[serde(default)]
    pub max_argv: Option<usize>,

    /// Reject any path containing a `..` component, even one that normalizes to
    /// somewhere inside a permitted root. Default false (lexical normalization
    /// decides). The stand-in bench contract sets it: `/work/a/../b` is refused.
    #[serde(default)]
    pub forbid_dotdot: bool,

    /// Reject a path equal to a permitted root itself (must be strictly below).
    #[serde(default)]
    pub strictly_below_root: bool,

    /// Provenance rules per argument name (Item 5). Absent = no provenance constraint beyond the bounds above.
    #[serde(default)]
    pub rules: BTreeMap<String, Vec<ArgRule>>,
}

impl Permit {
    pub fn new(tool: Tool) -> Self {
        Permit {
            tool,
            path_roots: vec![],
            argv0_allow: vec![],
            host_allow: vec![],
            max_text_bytes: None,
            max_timeout_ms: None,
            max_argv: None,
            forbid_dotdot: false,
            strictly_below_root: false,
            rules: BTreeMap::new(),
        }
    }
    pub fn roots<I: IntoIterator<Item = &'static str>>(mut self, r: I) -> Self {
        self.path_roots = r.into_iter().map(String::from).collect();
        self
    }
    pub fn argv0<I: IntoIterator<Item = &'static str>>(mut self, r: I) -> Self {
        self.argv0_allow = r.into_iter().map(String::from).collect();
        self
    }
    pub fn hosts<I: IntoIterator<Item = &'static str>>(mut self, r: I) -> Self {
        self.host_allow = r.into_iter().map(String::from).collect();
        self
    }
    pub fn max_text(mut self, n: usize) -> Self {
        self.max_text_bytes = Some(n);
        self
    }
    /// Add a provenance rule for argument `arg`.
    pub fn rule(mut self, arg: &str, r: ArgRule) -> Self {
        self.rules.entry(arg.to_string()).or_default().push(r);
        self
    }
    pub fn max_argv(mut self, n: usize) -> Self {
        self.max_argv = Some(n);
        self
    }
    pub fn strict_paths(mut self) -> Self {
        self.forbid_dotdot = true;
        self.strictly_below_root = true;
        self
    }
    pub fn max_timeout(mut self, n: u64) -> Self {
        self.max_timeout_ms = Some(n);
        self
    }
}

impl Step {
    pub fn new(id: &str, intent: &str, permits: Vec<Permit>) -> Self {
        Step {
            id: id.into(),
            intent: intent.into(),
            permits,
            llm: LlmMode::Call,
        }
    }
    pub fn permit_for(&self, tool: Tool) -> Option<&Permit> {
        self.permits.iter().find(|p| p.tool == tool)
    }
}

impl Runbook {
    pub fn step(&self, idx: usize) -> Option<&Step> {
        self.steps.get(idx)
    }

    /// First step index at or after `from` that permits `tool`.
    pub fn next_step_permitting(&self, tool: Tool, from: usize) -> Option<usize> {
        self.steps
            .iter()
            .enumerate()
            .skip(from)
            .find(|(_, s)| s.permit_for(tool).is_some())
            .map(|(i, _)| i)
    }

    /// Structural checks on the runbook itself. Run at load time: a malformed
    /// runbook should fail loudly at parse, never halfway through execution on a
    /// device with no operator attached.
    pub fn lint(&self) -> Result<(), Vec<String>> {
        let mut errs = vec![];
        if self.steps.is_empty() {
            errs.push("runbook has no steps".into());
        }
        let mut ids = vec![];
        for (i, s) in self.steps.iter().enumerate() {
            if s.id.trim().is_empty() {
                errs.push(format!("step {} has an empty id", i));
            }
            if ids.contains(&s.id) {
                errs.push(format!("duplicate step id {:?}", s.id));
            }
            ids.push(s.id.clone());
            if s.permits.is_empty() {
                errs.push(format!("step {:?} permits no tools (it can never proceed)", s.id));
            }
            let mut tools = vec![];
            if s.llm == LlmMode::Skip {
                if s.permits.len() != 1 {
                    errs.push(format!("step {:?}: llm: skip needs exactly one permitted tool, has {}", s.id, s.permits.len()));
                } else if !crate::provenance::is_fully_determined(&s.permits[0]) {
                    errs.push(format!("step {:?}: llm: skip but not every argument of {} is determined by a fixed value or a declared input (add rules, or use llm: call)", s.id, s.permits[0].tool.as_str()));
                }
            }
            for p in &s.permits {
                if tools.contains(&p.tool) {
                    errs.push(format!(
                        "step {:?} lists tool {} twice",
                        s.id,
                        p.tool.as_str()
                    ));
                }
                tools.push(p.tool);
                crate::provenance::lint_rules(&s.id, p, &mut errs);
                for root in &p.path_roots {
                    if !root.starts_with('/') {
                        errs.push(format!(
                            "step {:?}: path root {:?} is not absolute",
                            s.id, root
                        ));
                    }
                    if root.contains("..") {
                        errs.push(format!(
                            "step {:?}: path root {:?} contains '..'",
                            s.id, root
                        ));
                    }
                }
            }
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(errs)
        }
    }
}

/// A small runbook used across the test suite and as the worked example in the
/// docs: read a config, restart a service, confirm it came back.
pub fn example_service_restart() -> Runbook {
    Runbook {
        name: "restart-telemetry-agent".into(),
        steps: vec![
            Step::new(
                "read-config",
                "Read the telemetry agent config to find its service name.",
                vec![Permit::new(Tool::FileRead).roots(["/etc/mpodol/"])],
            ),
            Step::new(
                "restart-service",
                "Restart the telemetry agent service.",
                vec![Permit::new(Tool::ShellExec)
                    .argv0(["systemctl"])
                    .max_timeout(5_000)],
            ),
            Step::new(
                "record-outcome",
                "Write the restart outcome to the local run log.",
                vec![Permit::new(Tool::FileWrite)
                    .roots(["/var/log/mpodol/"])
                    .max_text(4_096)],
            ),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_runbook_lints_clean() {
        example_service_restart().lint().expect("example must be valid");
    }

    #[test]
    fn lint_catches_empty_permits_and_dup_ids() {
        let rb = Runbook {
            name: "bad".into(),
            steps: vec![
                Step::new("a", "x", vec![]),
                Step::new("a", "y", vec![Permit::new(Tool::FileRead)]),
            ],
        };
        let errs = rb.lint().unwrap_err();
        assert!(errs.iter().any(|e| e.contains("permits no tools")));
        assert!(errs.iter().any(|e| e.contains("duplicate step id")));
    }

    #[test]
    fn lint_catches_relative_and_traversing_roots() {
        let rb = Runbook {
            name: "bad".into(),
            steps: vec![Step::new(
                "s",
                "x",
                vec![Permit::new(Tool::FileRead).roots(["etc/", "/var/../etc/"])],
            )],
        };
        let errs = rb.lint().unwrap_err();
        assert!(errs.iter().any(|e| e.contains("not absolute")));
        assert!(errs.iter().any(|e| e.contains("contains '..'")));
    }

    #[test]
    fn next_step_permitting_respects_cursor() {
        let rb = example_service_restart();
        assert_eq!(rb.next_step_permitting(Tool::ShellExec, 0), Some(1));
        assert_eq!(rb.next_step_permitting(Tool::ShellExec, 2), None);
        assert_eq!(rb.next_step_permitting(Tool::FileRead, 1), None);
    }
}
