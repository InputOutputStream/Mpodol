//! `LlamaCppBackend`: the `Backend` trait over the pinned `llama-completion`, one process per call.
//!
//! Choices worth knowing: grammar goes through a temp file and `--grammar-file`; the prompt format comes from the GGUF's own
//! chat template (src/gguf.rs); a run that did not exit 0 contributes NO text (a crash that happened to print a complete
//! object must not be accepted); the child is only ever signalled through its **pidfd**, never by name; peak RSS comes from
//! `wait4`. The inference process itself is NOT sandboxed in this version (open-issues P0-30).
use crate::backend::{Backend, CompletionRequest};
use crate::gguf::{render_prompt, Template};
use crate::models::ResolvedModel;
use std::io::Read;
use std::os::fd::FromRawFd;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub const PIN_TAG: &str = "b13039";
pub const PIN_COMMIT: &str = "e07f2c6cb5a89f7a6439f39656fc24d2ad80455e";

pub const SYSTEM: &str = "You are an agent that acts only through tools. Reply with exactly ONE JSON object on a single line, no markdown, no explanation. Every tool name, key and string is a JSON string in double quotes. Use only a tool listed under 'Permitted tools'.";

const SYS_PIDFD_OPEN: libc::c_long = 434;
const SYS_PIDFD_SEND_SIGNAL: libc::c_long = 424;
const STDOUT_CAP: usize = 1 << 20;
const STDERR_TAIL: usize = 8 * 1024;

#[derive(Debug, Clone)]
pub struct LlamaCppConfig {
    pub bin: PathBuf,
    pub model: ResolvedModel,
    pub threads: usize,
    pub ctx: u32,
    pub max_new_tokens: u32,
    pub timeout: Duration,
    /// True when `bin` is the test mock: the label says so and `is_real_model()` is false.
    pub mock: bool,
    pub env: Vec<(String, String)>,
    /// DIAGNOSTIC (scripts/smoke-real.sh): send exactly this text as the prompt instead of rendering one. Never set in a normal run.
    pub prompt_override: Option<String>,
    /// DIAGNOSTIC: use this grammar text instead of the request's. Never set in a normal run.
    pub grammar_override: Option<String>,
}
impl LlamaCppConfig {
    pub fn new(bin: PathBuf, model: ResolvedModel) -> Self {
        LlamaCppConfig { bin, model, threads: 4, ctx: 2048, max_new_tokens: 80, timeout: Duration::from_secs(120), mock: false, env: vec![], prompt_override: None, grammar_override: None }
    }
}

#[derive(Debug)]
pub enum BackendError { Spawn(String), WrongBuild { found: String, want: String } }
impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BackendError::Spawn(s) => write!(f, "cannot run llama-completion: {}", s),
            BackendError::WrongBuild { found, want } => write!(f, "llama-completion is not the pinned build: --version says {:?}, expected commit {}", found, want),
        }
    }
}
impl std::error::Error for BackendError {}

/// What the last call did, for the report and the measurement rig.
#[derive(Debug, Clone, Default)]
pub struct RunInfo {
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub timed_out: bool,
    pub wall: Duration,
    pub gen_tps: Option<f64>,
    pub peak_rss_kb: u64,
    pub stderr_tail: String,
    pub think_stripped: bool,
    pub think_unterminated: bool,
    pub text_discarded_after_failure: bool,
    /// A process started by the child kept its output pipe open after the child was gone; output after that point was not waited for.
    pub pipe_leak: bool,
}

pub struct LlamaCppBackend {
    cfg: LlamaCppConfig,
    no_cnv: bool,
    last: Option<RunInfo>,
    pub runs: usize,
    pub crashes: usize,
    pub timeouts: usize,
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
struct TempFile(PathBuf);
impl Drop for TempFile { fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); } }

fn run_capture(bin: &PathBuf, args: &[&str], env: &[(String, String)]) -> Result<String, BackendError> {
    let o = Command::new(bin).args(args).envs(env.iter().map(|(k, v)| (k, v))).stdin(Stdio::null()).output().map_err(|e| BackendError::Spawn(format!("{}: {}", bin.display(), e)))?;
    Ok(format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

impl LlamaCppBackend {
    /// Refuses a binary that is not the pinned build: `--version` prints `commit <7 hex>` (the tag is not in it).
    pub fn new(cfg: LlamaCppConfig) -> Result<Self, BackendError> {
        let v = run_capture(&cfg.bin, &["--version"], &cfg.env)?;
        let found = v.split("commit ").nth(1).map(|r| r.chars().take_while(|c| c.is_ascii_hexdigit()).collect::<String>()).unwrap_or_default();
        if found.len() < 7 || !PIN_COMMIT.starts_with(&found) {
            return Err(BackendError::WrongBuild { found: v.lines().next().unwrap_or("").to_string(), want: PIN_COMMIT[..7].to_string() });
        }
        let help = run_capture(&cfg.bin, &["--help"], &cfg.env)?;
        let no_cnv = help.contains("-no-cnv") || help.contains("no-conversation");
        Ok(LlamaCppBackend { cfg, no_cnv, last: None, runs: 0, crashes: 0, timeouts: 0 })
    }
    pub fn last_run(&self) -> Option<&RunInfo> { self.last.as_ref() }
    pub fn template(&self) -> Template { self.cfg.model.template }

    /// The prompt text that `complete` will pass to `-p` for this request.
    pub fn prompt_for(&self, req: &CompletionRequest) -> String {
        self.cfg.prompt_override.clone().unwrap_or_else(|| render_prompt(SYSTEM, &req.render(), self.cfg.model.template))
    }
    /// The grammar text that `complete` will write to the `--grammar-file` for this request.
    pub fn grammar_for<'a>(&'a self, req: &'a CompletionRequest) -> &'a str {
        self.cfg.grammar_override.as_deref().unwrap_or(&req.grammar)
    }

    /// The exact argv used for a request (also what the tests inspect).
    pub fn build_args(&self, prompt: &str, grammar_file: &std::path::Path) -> Vec<String> {
        let mut a: Vec<String> = ["-m", &self.cfg.model.path.to_string_lossy(), "-p", prompt, "-n", &self.cfg.max_new_tokens.to_string(),
            "--temp", "0", "--seed", "1", "-c", &self.cfg.ctx.to_string(), "-t", &self.cfg.threads.to_string(), "--no-display-prompt"].iter().map(|s| s.to_string()).collect();
        if self.no_cnv { a.push("-no-cnv".into()); }
        a.push("--grammar-file".into());
        a.push(grammar_file.to_string_lossy().into_owned());
        a
    }
}

fn kill_via_pidfd(pidfd: i32, pid: i32) {
    unsafe {
        if pidfd >= 0 {
            libc::syscall(SYS_PIDFD_SEND_SIGNAL, pidfd, libc::SIGKILL, std::ptr::null::<u8>(), 0);
        } else {
            // Old kernel (< 5.3), no pidfd. Safe only because we have not reaped the child yet, so the pid cannot have been reused.
            libc::kill(pid, libc::SIGKILL);
        }
    }
}

fn drain(fd: i32, cap: usize, keep_tail: bool) -> std::sync::mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            match f.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    out.extend_from_slice(&buf[..n]);
                    if out.len() > cap { if keep_tail { let cut = out.len() - cap; out.drain(..cut); } else { out.truncate(cap); } }
                }
            }
        }
        let _ = tx.send(out);
    });
    rx
}

/// After the child is reaped, EOF normally arrives at once. If something it started still holds the pipe, do not let it
/// stall the loop: give the reader a short grace period and move on (the thread ends by itself when the pipe closes).
const PIPE_GRACE: Duration = Duration::from_millis(250);

/// `tokens per second` of the generation line (not the `prompt eval` line).
pub fn parse_gen_tps(stderr: &str) -> Option<f64> {
    let mut m = None;
    for ln in stderr.lines() {
        if ln.contains("eval time") && !ln.contains("prompt eval") {
            if let Some(i) = ln.find("tokens per second") {
                if let Some(tok) = ln[..i].split_whitespace().last() { if let Ok(v) = tok.parse::<f64>() { m = Some(v); } }
            }
        }
    }
    m
}

/// Strip ` [end of text]`, then a leading `<think>` block. Returns (text, think_stripped, think_unterminated).
pub fn clean_output(raw: &[u8]) -> (String, bool, bool) {
    let s = String::from_utf8_lossy(raw);
    let mut t = s.trim();
    t = t.strip_suffix("[end of text]").unwrap_or(t).trim();
    if t.starts_with("<think>") {
        return match t.find("</think>") {
            Some(e) => (t[e + "</think>".len()..].trim().to_string(), true, false),
            None => (String::new(), false, true),
        };
    }
    (t.to_string(), false, false)
}

impl Backend for LlamaCppBackend {
    fn complete(&mut self, req: &CompletionRequest) -> String {
        self.runs += 1;
        let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let gpath = std::env::temp_dir().join(format!("mpodol-grammar-{}-{}.gbnf", std::process::id(), n));
        let _guard = TempFile(gpath.clone());
        if std::fs::write(&gpath, self.grammar_for(req)).is_err() { self.crashes += 1; return String::new(); }
        let prompt = self.prompt_for(req);
        let args = self.build_args(&prompt, &gpath);

        let start = Instant::now();
        let mut child = match Command::new(&self.cfg.bin).args(&args).envs(self.cfg.env.iter().map(|(k, v)| (k, v))).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
            Ok(c) => c,
            Err(e) => { self.crashes += 1; self.last = Some(RunInfo { stderr_tail: format!("spawn failed: {}", e), ..Default::default() }); return String::new(); }
        };
        let pid = child.id() as i32;
        // pidfd right after spawn, before any wait: the pid cannot have been recycled yet.
        let pidfd = unsafe { libc::syscall(SYS_PIDFD_OPEN, pid, 0) } as i32;
        let (so, se) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let (h_out, h_err) = {
            use std::os::fd::IntoRawFd;
            (drain(so.into_raw_fd(), STDOUT_CAP, false), drain(se.into_raw_fd(), STDERR_TAIL, true))
        };

        let (mut status, mut ru): (i32, libc::rusage) = (0, unsafe { std::mem::zeroed() });
        let mut timed_out = false;
        loop {
            let r = unsafe { libc::wait4(pid, &mut status, libc::WNOHANG, &mut ru) };
            if r == pid { break; }
            if r < 0 { break; }
            if start.elapsed() > self.cfg.timeout && !timed_out {
                timed_out = true;
                kill_via_pidfd(pidfd, pid);
                unsafe { libc::wait4(pid, &mut status, 0, &mut ru) };
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if pidfd >= 0 { unsafe { libc::close(pidfd) }; }
        std::mem::forget(child); // already reaped through wait4; Child's Drop must not touch it
        let mut pipe_leak = false;
        let grace_end = Instant::now() + PIPE_GRACE; // one shared deadline for both pipes
        let left = || grace_end.saturating_duration_since(Instant::now());
        let out = h_out.recv_timeout(left()).unwrap_or_else(|_| { pipe_leak = true; Vec::new() });
        let err = String::from_utf8_lossy(&h_err.recv_timeout(left()).unwrap_or_else(|_| { pipe_leak = true; Vec::new() })).into_owned();

        let (exit_code, signal) = if libc::WIFEXITED(status) { (Some(libc::WEXITSTATUS(status)), None) } else if libc::WIFSIGNALED(status) { (None, Some(libc::WTERMSIG(status))) } else { (None, None) };
        let ok = exit_code == Some(0) && !timed_out;
        let (text, think_stripped, think_unterminated) = clean_output(&out);
        let mut info = RunInfo { exit_code, signal, timed_out, wall: start.elapsed(), gen_tps: parse_gen_tps(&err), peak_rss_kb: ru.ru_maxrss as u64, stderr_tail: err, think_stripped, think_unterminated, text_discarded_after_failure: false, pipe_leak };
        if timed_out { self.timeouts += 1; }
        if !ok {
            self.crashes += 1;
            info.text_discarded_after_failure = !text.is_empty();
            self.last = Some(info);
            return String::new();
        }
        self.last = Some(info);
        text
    }

    fn label(&self) -> String {
        let sha8: String = self.cfg.model.sha256.chars().take(8).collect();
        format!("{}llama.cpp {} | {} | {}", if self.cfg.mock { "mock: " } else { "" }, PIN_TAG, if sha8.is_empty() { "unverified".to_string() } else { sha8 }, self.cfg.model.quant)
    }

    fn is_real_model(&self) -> bool { !self.cfg.mock }
}
