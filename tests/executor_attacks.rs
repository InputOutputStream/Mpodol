//! P0-4 / P0-5 closing criterion: the attack tests, run THROUGH the executor (validator -> executor -> RootDir/sandbox).
use mpodol_core::action::parse_action;
use mpodol_core::event::Durability;
use mpodol_core::executor::{ExecError, Executor};
use mpodol_core::provenance::Inputs;
use mpodol_core::sandbox::caps::{probe, Cap};
use mpodol_core::sandbox::fs::FsError;
use mpodol_core::sandbox::NamespaceBackend;
use mpodol_core::{validate, EventLog, Runbook};
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Fix { root: PathBuf, outside: PathBuf, rb: Runbook }

fn fixture(tag: &str) -> Fix {
    let base = PathBuf::from(format!("/var/tmp/mpodol-exec-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (root, outside) = (base.join("root"), base.join("outside"));
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(root.join("pub.txt"), "PUBLIC").unwrap();
    std::fs::write(root.join("sub/inner.txt"), "INNER").unwrap();
    std::fs::write(outside.join("secret.txt"), "SECRET").unwrap();
    symlink(outside.join("secret.txt"), root.join("link_out")).unwrap();
    symlink(&outside, root.join("dirlink")).unwrap();
    let r = format!("{}/", root.display());
    let rb: Runbook = serde_json::from_str(&format!(r#"{{"name":"exec","steps":[{{"id":"s","intent":"exercise the executor","permits":[
        {{"tool":"read_file","path_roots":["{r}"],"forbid_dotdot":true,"strictly_below_root":true}},
        {{"tool":"list_dir","path_roots":["{r}"],"forbid_dotdot":true,"strictly_below_root":true}},
        {{"tool":"write_file","path_roots":["{r}"],"forbid_dotdot":true,"strictly_below_root":true,"max_text_bytes":100}},
        {{"tool":"run_cmd","path_roots":["{r}"],"argv0_allow":["ls","cat","grep"],"max_argv":6}},
        {{"tool":"done"}}]}}]}}"#)).unwrap();
    rb.lint().unwrap();
    Fix { root, outside, rb }
}
fn executor() -> Executor { Executor::new(Box::new(NamespaceBackend::new())) }
fn log(tag: &str) -> EventLog { EventLog::open(std::env::temp_dir().join(format!("mpodol-exec-{}-{}.log", tag, std::process::id())), Durability::Relaxed).unwrap().0 }
fn act(tool: &str, args: &str) -> mpodol_core::Action { parse_action(&format!(r#"{{"tool":"{}","args":{}}}"#, tool, args)).unwrap() }
fn read(p: &std::path::Path) -> mpodol_core::Action { act("read_file", &format!(r#"{{"path":"{}"}}"#, p.display())) }
fn no() -> Inputs { Inputs::new() }
fn escaped<T: std::fmt::Debug>(r: &Result<T, ExecError>) -> bool { matches!(r, Err(ExecError::Fs(FsError::Escape(_)))) }

#[test]
fn the_validator_accepts_a_symlink_path_and_the_executor_still_refuses_it() {
    let f = fixture("sym");
    let (mut ex, mut lg) = (executor(), log("sym"));
    for (what, a) in [("file symlink out", read(&f.root.join("link_out"))), ("through a symlinked dir", read(&f.root.join("dirlink/secret.txt")))] {
        // the hole documented on normalize_lexical: lexically this path is inside the root, so validation passes
        validate(&f.rb, 0, &a).unwrap_or_else(|e| panic!("{}: the validator was expected to accept this path: {:?}", what, e.reason));
        let r = ex.execute(&f.rb, 0, &a, &no(), &mut lg);
        assert!(escaped(&r), "{}: {:?}", what, r.map(|o| o.text));
    }
    let l = act("list_dir", &format!(r#"{{"path":"{}"}}"#, f.root.join("dirlink").display()));
    assert!(escaped(&ex.execute(&f.rb, 0, &l, &no(), &mut lg)), "listing a symlinked directory must be refused too");
}

#[test]
fn normal_reads_listings_and_writes_work() {
    let f = fixture("ok");
    let (mut ex, mut lg) = (executor(), log("ok"));
    assert_eq!(ex.execute(&f.rb, 0, &read(&f.root.join("pub.txt")), &no(), &mut lg).unwrap().text, "PUBLIC");
    assert_eq!(ex.execute(&f.rb, 0, &read(&f.root.join("sub/inner.txt")), &no(), &mut lg).unwrap().text, "INNER");
    let l = ex.execute(&f.rb, 0, &act("list_dir", &format!(r#"{{"path":"{}"}}"#, f.root.join("sub").display())), &no(), &mut lg).unwrap();
    assert_eq!(l.text, "inner.txt");
    let w = act("write_file", &format!(r#"{{"path":"{}","content":"line1\nline2"}}"#, f.root.join("sub/new.txt").display()));
    ex.execute(&f.rb, 0, &w, &no(), &mut lg).unwrap();
    assert_eq!(std::fs::read_to_string(f.root.join("sub/new.txt")).unwrap(), "line1\nline2");
    let d = ex.execute(&f.rb, 0, &act("done", r#"{"summary":"all good"}"#), &no(), &mut lg).unwrap();
    assert_eq!(d.text, "all good");
}

#[test]
fn writes_cannot_follow_symlinks_out_of_the_root() {
    let f = fixture("w");
    let (mut ex, mut lg) = (executor(), log("w"));
    for p in ["link_out", "dirlink/planted.txt"] {
        let a = act("write_file", &format!(r#"{{"path":"{}","content":"PWNED"}}"#, f.root.join(p).display()));
        validate(&f.rb, 0, &a).expect("validator accepts the lexical path");
        let r = ex.execute(&f.rb, 0, &a, &no(), &mut lg);
        assert!(escaped(&r), "{}: {:?}", p, r.map(|o| o.text));
    }
    assert_eq!(std::fs::read_to_string(f.outside.join("secret.txt")).unwrap(), "SECRET", "the file outside must be untouched");
    assert!(!f.outside.join("planted.txt").exists());
    let big = act("write_file", &format!(r#"{{"path":"{}","content":"{}"}}"#, f.root.join("big.txt").display(), "x".repeat(200)));
    assert!(ex.execute(&f.rb, 0, &big, &no(), &mut lg).is_err(), "over the permit's text cap");
}

#[test]
fn a_fifo_is_refused_without_hanging() {
    let f = fixture("fifo");
    let c = std::ffi::CString::new(f.root.join("ff").to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let (tx, rx) = std::sync::mpsc::channel();
    let path = f.root.join("ff");
    std::thread::spawn(move || {
        let f = fixture("fifo2");
        let (mut ex, mut lg) = (executor(), log("fifo"));
        let _ = f;
        let rb: Runbook = serde_json::from_str(&format!(r#"{{"name":"x","steps":[{{"id":"s","intent":"i","permits":[{{"tool":"read_file","path_roots":["{}/"]}}]}}]}}"#, path.parent().unwrap().display())).unwrap();
        tx.send(ex.execute(&rb, 0, &read(&path), &no(), &mut lg).map(|o| o.text).map_err(|e| e.to_string())).ok();
    });
    let r = rx.recv_timeout(Duration::from_secs(10)).expect("reading a FIFO hung the executor");
    assert!(r.unwrap_err().contains("not a regular file"));
}

#[test]
fn swap_race_through_the_executor_has_zero_escapes() {
    let f = fixture("race");
    let (mut ex, mut lg) = (executor(), log("race"));
    std::fs::write(f.root.join("target"), "PUBLIC").unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let (r2, o2, s2) = (f.root.clone(), f.outside.clone(), stop.clone());
    let flipper = std::thread::spawn(move || {
        let mut i = 0u64;
        while !s2.load(Ordering::Relaxed) {
            let tmp = r2.join(".tmp_flip");
            let _ = std::fs::remove_file(&tmp);
            if i % 2 == 0 { std::fs::write(&tmp, "PUBLIC").unwrap(); } else { symlink(o2.join("secret.txt"), &tmp).unwrap(); }
            let _ = std::fs::rename(&tmp, r2.join("target"));
            i += 1;
        }
    });
    let a = read(&f.root.join("target"));
    let (mut iters, mut escapes, mut refused) = (0u64, 0u64, 0u64);
    let start = Instant::now();
    while iters < 60_000 && start.elapsed() < Duration::from_secs(8) {
        match ex.execute(&f.rb, 0, &a, &no(), &mut lg) { Ok(o) => { if o.text == "SECRET" { escapes += 1; } } Err(_) => refused += 1 }
        iters += 1;
    }
    stop.store(true, Ordering::Relaxed);
    flipper.join().unwrap();
    println!("executor swap race: {} iterations, {} escapes, {} refused", iters, escapes, refused);
    assert!(iters > 1000);
    assert_eq!(escapes, 0);
}

#[test]
fn commands_run_confined_and_cannot_reach_what_the_validator_cannot_see() {
    let c = probe();
    if !(c.userns.ok() && c.landlock.ok() && c.seccomp.ok()) { println!("SANDBOX-SKIP: run_cmd tests need userns+landlock+seccomp"); return; }
    let f = fixture("cmd");
    let (mut ex, mut lg) = (executor(), log("cmd"));
    let ls = act("run_cmd", &format!(r#"{{"argv":["ls","{}"]}}"#, f.root.display()));
    let o = ex.execute(&f.rb, 0, &ls, &no(), &mut lg).unwrap();
    assert_eq!(o.exit_code, Some(0), "{}", o.text);
    assert!(o.text.contains("pub.txt"), "{}", o.text);
    assert!(o.layers.iter().any(|l| l.contains("pivot_root")) && o.layers.iter().any(|l| l.contains("seccomp")), "{:?}", o.layers);
    // argv operands are NOT path-checked by the validator: the sandbox is what keeps `cat` inside the roots
    let outside = act("run_cmd", &format!(r#"{{"argv":["cat","{}"]}}"#, f.outside.join("secret.txt").display()));
    validate(&f.rb, 0, &outside).expect("validator does not inspect argv operands");
    let o = ex.execute(&f.rb, 0, &outside, &no(), &mut lg).unwrap();
    assert!(!o.text.contains("SECRET") && o.exit_code != Some(0), "{:?}", o);
    // a symlink inside the root pointing out: the target does not exist inside the sandbox
    let via = act("run_cmd", &format!(r#"{{"argv":["cat","{}"]}}"#, f.root.join("link_out").display()));
    let o = ex.execute(&f.rb, 0, &via, &no(), &mut lg).unwrap();
    assert!(!o.text.contains("SECRET") && o.exit_code != Some(0), "{:?}", o);
    let own = act("run_cmd", &format!(r#"{{"argv":["cat","{}"]}}"#, f.root.join("pub.txt").display()));
    assert_eq!(ex.execute(&f.rb, 0, &own, &no(), &mut lg).unwrap().text, "PUBLIC");
}

#[test]
fn unvalidated_or_unsupported_actions_do_not_run() {
    let f = fixture("rej");
    let (mut ex, mut lg) = (executor(), log("rej"));
    let e = ex.execute(&f.rb, 0, &read(std::path::Path::new("/etc/passwd")), &no(), &mut lg).unwrap_err();
    assert!(matches!(e, ExecError::Rejected(_)), "{}", e);
    let e = ex.execute(&f.rb, 0, &act("run_cmd", r#"{"argv":["rm","-rf","/"]}"#), &no(), &mut lg).unwrap_err();
    assert!(matches!(e, ExecError::Rejected(_)), "{}", e);
    let e = ex.execute(&f.rb, 0, &act("read_file", r#"{}"#), &no(), &mut lg).unwrap_err();
    assert!(matches!(e, ExecError::Rejected(_)), "{}", e);
    let e = ex.execute(&f.rb, 0, &act("http_fetch", r#"{"url":"http://x"}"#), &no(), &mut lg).unwrap_err();
    assert!(matches!(e, ExecError::Rejected(_)), "a tool the step does not permit is rejected before anything else: {}", e);
}

#[test]
fn degraded_isolation_is_logged_and_commands_are_refused() {
    let f = fixture("deg");
    let mut caps = probe();
    caps.userns = Cap::Missing("simulated".into());
    caps.landlock = Cap::Missing("simulated".into());
    let mut ex = Executor::new(Box::new(NamespaceBackend::with_caps(caps)));
    let path = std::env::temp_dir().join(format!("mpodol-exec-degraded-{}.log", std::process::id()));
    let _ = std::fs::remove_file(&path);
    {
        let (mut lg, _) = EventLog::open(&path, Durability::Relaxed).unwrap();
        // file access still works through the openat2 boundary, with a notice
        let o = ex.execute(&f.rb, 0, &read(&f.root.join("pub.txt")), &no(), &mut lg).unwrap();
        assert_eq!(o.text, "PUBLIC");
        assert!(o.notice.as_deref().unwrap_or("").contains("degraded isolation"), "{:?}", o.notice);
        // commands do not
        let e = ex.execute(&f.rb, 0, &act("run_cmd", &format!(r#"{{"argv":["ls","{}"]}}"#, f.root.display())), &no(), &mut lg).unwrap_err();
        assert!(matches!(e, ExecError::Refused(_)) && e.to_string().contains("REFUSED run_cmd"), "{}", e);
        // and the symlink attack is still refused in degraded mode
        assert!(escaped(&ex.execute(&f.rb, 0, &read(&f.root.join("link_out")), &no(), &mut lg)));
    }
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("isolation_notice"), "the degraded decision must be in the event log");
    assert!(text.contains("\"kind\":\"observation\"") || text.contains("observation"), "observations are logged");
}
