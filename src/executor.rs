//! The executor: the only place where a validated action touches the filesystem or starts a process (Item 6a).
//!
//! * `read_file`/`list_dir`/`write_file` (and the legacy `file_read`/`file_write`) go through `sandbox::fs::RootDir`:
//!   `openat2(RESOLVE_BENEATH)` relative to a directory fd of the permitted root, then fd-only checks (P0-4, P0-5).
//! * `run_cmd` goes through a `SandboxBackend` (namespaces, pivot_root, Landlock, seccomp, limits).
//! * `execute` re-runs BOTH validator passes itself, so an action that was not validated cannot be executed.
//! * Fail closed: missing isolation refuses and says what is missing; a degraded mode is logged as an `IsolationNotice` event.
//! Not executed in this version (explicit `Unsupported`): `shell_exec`, `file_edit`, `http_fetch`, `search`.
use crate::action::{Action, ArgValue, Tool};
use crate::event::{EventKind, EventLog};
use crate::provenance::{validate_with_inputs, Inputs};
use crate::runbook::Runbook;
use crate::sandbox::backend::{Limits, Root, SandboxBackend, SandboxError, StepSpec};
use crate::sandbox::fs::{split_under_roots, FsError, RootDir};
use crate::sandbox::policy::{decide, Decision, Needs};
use crate::validate::Reject;
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug)]
pub enum ExecError {
    /// The validator refused the action (the executor validates again on its own).
    Rejected(Reject),
    /// Isolation is missing for this kind of action.
    Refused(Decision),
    Fs(FsError),
    Sandbox(SandboxError),
    Unsupported(String),
    Setup(String),
}
impl std::fmt::Display for ExecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExecError::Rejected(r) => write!(f, "validation: {}", r.reason),
            ExecError::Refused(d) => write!(f, "{}", d.notice.clone().unwrap_or_else(|| "refused".into())),
            ExecError::Fs(e) => write!(f, "{}", e),
            ExecError::Sandbox(e) => write!(f, "{}", e),
            ExecError::Unsupported(s) => write!(f, "not supported by this executor: {}", s),
            ExecError::Setup(s) => write!(f, "{}", s),
        }
    }
}
impl std::error::Error for ExecError {}

#[derive(Debug, Clone)]
pub struct Observation {
    pub text: String,
    pub truncated: bool,
    pub exit_code: Option<i32>,
    /// Isolation layers that applied (empty for in-process file access).
    pub layers: Vec<String>,
    pub notice: Option<String>,
}

pub struct Executor {
    sandbox: Box<dyn SandboxBackend>,
    roots: HashMap<String, RootDir>,
    pub limits: Limits,
    pub max_observation_bytes: usize,
    pub max_list_entries: usize,
}

impl Executor {
    pub fn new(sandbox: Box<dyn SandboxBackend>) -> Executor {
        Executor { sandbox, roots: HashMap::new(), limits: Limits::default(), max_observation_bytes: 8 * 1024, max_list_entries: 200 }
    }

    fn root(&mut self, root: &str) -> Result<&RootDir, ExecError> {
        if !self.roots.contains_key(root) {
            let rd = RootDir::open(Path::new(root)).map_err(ExecError::Fs)?;
            self.roots.insert(root.to_string(), rd);
        }
        Ok(&self.roots[root])
    }

    fn cap(&self, s: &str) -> (String, bool) {
        if s.len() <= self.max_observation_bytes { return (s.to_string(), false); }
        let mut cut = self.max_observation_bytes;
        while !s.is_char_boundary(cut) { cut -= 1; }
        (s[..cut].to_string(), true)
    }

    /// Validate (both passes) and execute one action of step `step_idx`.
    pub fn execute(&mut self, rb: &Runbook, step_idx: usize, action: &Action, inputs: &Inputs, log: &mut EventLog) -> Result<Observation, ExecError> {
        validate_with_inputs(rb, step_idx, action, inputs).map_err(ExecError::Rejected)?;
        let step = rb.steps.get(step_idx).ok_or_else(|| ExecError::Setup("no such step".into()))?;
        let permit = step.permit_for(action.tool).ok_or_else(|| ExecError::Setup("tool not permitted at this step".into()))?;
        let step_id = step.id.clone();

        let exec = action.tool == Tool::RunCmd;
        let decision = decide(&self.sandbox.probe(), Needs { exec, no_net: true });
        if let Some(ev) = decision.to_event(&step_id) { let _ = log.append(ev); }
        if !decision.allowed { return Err(ExecError::Refused(decision)); }

        let arg = |name: &str| action.args.get(name).and_then(|v| v.as_str()).map(String::from);
        let obs = match action.tool {
            Tool::ReadFile | Tool::FileRead => {
                let (rd, rel) = self.locate(&permit.path_roots, &arg("path").unwrap_or_default())?;
                let cap = permit.max_text_bytes.unwrap_or(64 * 1024) as u64;
                let bytes = rd.read_file(&rel, cap).map_err(ExecError::Fs)?;
                let (text, truncated) = self.cap(&String::from_utf8_lossy(&bytes));
                Observation { text, truncated, exit_code: None, layers: vec![], notice: decision.notice.clone() }
            }
            Tool::ListDir => {
                let max_entries = self.max_list_entries;
                let (rd, rel) = self.locate(&permit.path_roots, &arg("path").unwrap_or_default())?;
                let names = rd.list_dir(&rel, max_entries).map_err(ExecError::Fs)?;
                let (text, truncated) = self.cap(&names.join("\n"));
                Observation { text, truncated, exit_code: None, layers: vec![], notice: decision.notice.clone() }
            }
            Tool::WriteFile | Tool::FileWrite => {
                let (rd, rel) = self.locate(&permit.path_roots, &arg("path").unwrap_or_default())?;
                let content = arg("content").unwrap_or_default();
                let cap = permit.max_text_bytes.unwrap_or(64 * 1024) as u64;
                rd.write_file(&rel, content.as_bytes(), cap).map_err(ExecError::Fs)?;
                Observation { text: format!("wrote {} bytes", content.len()), truncated: false, exit_code: None, layers: vec![], notice: decision.notice.clone() }
            }
            Tool::RunCmd => {
                let argv: Vec<String> = match action.args.get("argv") { Some(ArgValue::List(l)) => l.iter().filter_map(|x| x.as_str().map(String::from)).collect(), _ => vec![] };
                // Roots visible to the command: every path root of the step; writable only where the step also permits writing.
                let mut roots: Vec<Root> = vec![];
                for p in &step.permits {
                    let writes = matches!(p.tool, Tool::WriteFile | Tool::FileWrite);
                    for r in &p.path_roots {
                        let path = r.trim_end_matches('/').to_string();
                        if path.is_empty() { return Err(ExecError::Setup("the filesystem root cannot be a path root".into())); }
                        match roots.iter_mut().find(|x| x.path == path) { Some(x) => x.writable |= writes, None => roots.push(Root { path, writable: writes }) }
                    }
                }
                let mut limits = self.limits.clone();
                if let Some(t) = permit.max_timeout_ms { limits.wall_ms = limits.wall_ms.min(t); }
                let o = self.sandbox.run_step(&StepSpec { argv, roots, allow_net: false, limits }).map_err(ExecError::Sandbox)?;
                let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
                let (text, truncated) = self.cap(&text);
                let mut layers = o.layers.clone();
                layers.extend(o.not_applied.iter().map(|n| format!("NOT APPLIED: {}", n)));
                Observation { text, truncated, exit_code: o.exit_code.or(o.signal.map(|s| 128 + s)), layers, notice: o.notice }
            }
            Tool::Done => Observation { text: arg("summary").unwrap_or_default(), truncated: false, exit_code: None, layers: vec![], notice: None },
            other => return Err(ExecError::Unsupported(other.as_str().to_string())),
        };
        let _ = log.append(EventKind::Observation { step_id, exit_code: obs.exit_code, text: obs.text.clone() });
        Ok(obs)
    }

    /// Absolute path -> (directory fd of the permitted root it lies under, path relative to it). Fail closed without roots.
    fn locate(&mut self, roots: &[String], abs: &str) -> Result<(&RootDir, String), ExecError> {
        if roots.is_empty() { return Err(ExecError::Setup("file access needs at least one path root in the permit".into())); }
        let (i, rel) = split_under_roots(roots, abs).ok_or_else(|| ExecError::Fs(FsError::Escape(format!("{:?} is not under a permitted root", abs))))?;
        let root = roots[i].trim_end_matches('/').to_string();
        let root = if root.is_empty() { "/".to_string() } else { root };
        Ok((self.root(&root)?, rel))
    }
}
